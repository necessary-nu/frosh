# Error Pages

Frosh provides structured HTTP errors (`HttpError`), directory-scoped `_error.rs` boundaries, and app-level `.not_found(...)` / `.on_error(...)` handlers.

## Raising Errors (`HttpError`)

Return an `HttpError` (converted into `poem::Error` with `.into()`) from any route handler or middleware:

```rust
// src/routes/orders/[id].rs
use frosh::prelude::*;

use crate::state::AppState;

pub async fn get(ctx: Context<AppState>) -> RouteResult {
    let id = ctx.param("id").unwrap_or_default();
    let Ok(number) = id.parse::<u32>() else {
        return Err(HttpError::not_found(format!("No such order: {id}")).into());
    };
    Ok(ctx.render(rsx! { h1 { "Order {number}" } }))
}
```

There is a constructor for each common status: `HttpError::bad_request`, `unauthorized`, `forbidden`, `not_found` and `internal`. `HttpError::new(status, message)` takes any other, and `HttpError::with_source(status, message, error)` keeps the error that caused it. Without an error page, the message is what the visitor sees.

## File-Based Error Boundaries (`_error.rs`)

Create `routes/_error.rs` (or a nested `routes/blog/_error.rs`) and export `pub async fn error(ctx: Context<S>, err: frosh::poem::Error) -> frosh::poem::Response`.

Use `ctx.render_error(&err, rsx! { ... })` to render the error page wrapped in your `_app.rs` and active `_layout.rs` chain while preserving the HTTP error status code:

```rust
// src/routes/_error.rs
use frosh::poem::{Error, Response};
use frosh::prelude::*;

use crate::state::AppState;

pub async fn error(ctx: Context<AppState>, err: Error) -> Response {
    let status = err.status().as_u16();
    let heading = if status == 404 {
        "Page not found"
    } else {
        "Something went wrong"
    };

    ctx.render_error(
        &err,
        rsx! {
            Head { title { "{status} - {heading}" } }
            section { class: "error-page",
                h1 { "{status}" }
                p { "{heading}" }
                a { href: "/", "Back to home" }
            }
        },
    )
}
```

`frosh gen` fails when an `_error.rs` does not export `error` (`pub use` counts).

When an error occurs inside a nested directory, Frosh walks upward to find the nearest `_error.rs` (`routes/blog/_error.rs` before `routes/_error.rs`).

A URL that matches no route is handled the same way, starting from the deepest directory it lies in: `/blog/a/missing` gets `routes/blog/_error.rs` with a 404 error, after the middleware of `routes/` and `routes/blog/` and within their layouts. An app-level `.not_found(...)` handler takes over all of these URLs, so leave it out if you want `_error.rs` to answer them.

A hand-written `FsRouter` does this with `.boundary(...)`:

```rust,fragment
async fn show_post(ctx: Context<AppState>) -> RouteResult {
    let slug = ctx.param("slug").unwrap_or_default();
    Err(HttpError::not_found(format!("No post named {slug}")).into())
}

async fn blog_error(ctx: Context<AppState>, err: frosh::poem::Error) -> frosh::poem::Response {
    ctx.render_error(&err, rsx! { h1 { "The blog has no such page" } })
}

let router = FsRouter::default()
    .route(FsRoute::new("/blog/:slug").get(show_post))
    .boundary(FsRoute::new("/blog").with_error_handler(blog_error));
```

## Programmatic Handlers

You can also register fallbacks directly on `App<S>`:

```rust,fragment
use frosh::poem::{Response, http::StatusCode};

let app = App::<AppState>::new()
    // Answers every URL that no route matches, in place of `_error.rs`.
    .not_found(|ctx| async move {
        Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(format!("Not found: {}", ctx.url().path()))
    })
    .on_error(|_ctx, err| async move {
        Response::builder()
            .status(err.status())
            .body(format!("Error {}: {err}", err.status().as_u16()))
    });
```

A file route's error goes to its nearest `_error.rs` first. If there is none, or if it returns an error itself, the error goes on to the app's `.on_error(...)`. A mounted app's errors go to that app's handlers, then to the outer app's.

## Panics and Failing Components

A panic in a handler, middleware, page, component or layout is a `500` error, and goes through the same error handlers. The error only says `Internal Server Error`, so an error page that shows it gives nothing away. The message of the panic is in the server's output, where Rust prints it, and Frosh logs the method and path of the request after it. If an error handler panics too, its error goes on like any other, and in the end the visitor gets a plain `500`.

A page function or a component that returns an error fails the page in the same way. An `HttpError` keeps its status and message:

```rust
// src/routes/orders/index.rs
use frosh::prelude::*;

use crate::state::AppState;

#[component]
fn LatestOrder(numbers: Vec<u32>) -> Element {
    let Some(number) = numbers.last() else {
        Err(HttpError::not_found("No orders yet"))?
    };
    rsx! { p { "Order {number}" } }
}

pub async fn page(_ctx: Context<AppState>) -> Element {
    rsx! { LatestOrder { numbers: Vec::new() } }
}
```

To lose only a part of the page, put that part into an `ErrorBoundary` of Dioxus. If a component in it fails, the page shows the fallback there and keeps its status, and Frosh logs the error with the path of the request:

```rust
// src/components/reviews.rs
use frosh::prelude::*;

#[component]
fn Reviews(product: u32) -> Element {
    Err(HttpError::internal(format!("No reviews of {product}")))?
}

#[component]
pub fn ReviewSection(product: u32) -> Element {
    rsx! {
        ErrorBoundary {
            handle_error: |_errors| rsx! { p { "The reviews are not available right now." } },
            Reviews { product }
        }
    }
}
```

- The boundary also takes the errors of islands, of the slots shown or passed on in it, and of a plain function that returns an `Element` and is called in it, as in `{latest_reviews()}`. Islands in its fallback hydrate like any others.
- If several components fail, `errors.error()` is the first error.
- Inside an island, a boundary shows its fallback on the server and in the browser. An event handler can call `errors.clear_errors()` to try the children again.
- If the fallback fails, the next boundary around it takes that error. Without one, the page fails.
- To show the fallback, the server renders the page once more from the start. A component must therefore not use up something that it can take only once.

There are two limits:

- The status of a streamed page is sent with its shell. A [boundary](forms-and-data-fetching.md#streaming-ssr-ctxrender_stream) that panics later keeps its fallback.
- With `panic = "abort"` in the Cargo profile of the server, a panic ends the process, and nothing can answer the request. Set it for `wasm-release` only.

## Error Pages and Middleware

An error handler runs where the error leaves the middleware chain, so its page passes back through the middleware outside that point like any other response. It carries the CSP, CORS and other headers they add, and `ctx.csp_nonce()` and `ctx.state()` return what they set.

For a middleware this means that `ctx.next().await` returns the finished error page as `Ok(response)`, with the error's status, when a handler answers it. It returns `Err` only when no handler inside its app or route answers the error.

## Method Not Allowed (`405`)

When a path matches a route that does not implement the requested HTTP method, Frosh automatically returns `405 Method Not Allowed` with an `Allow` header listing the valid methods for that path. `ctx.render_error` keeps that header on an `_error.rs` page. If one of your own error types needs another header, such as `Retry-After`, set it with `ctx.render_with` and `RenderOptions::default().status(...).header(...)`.
