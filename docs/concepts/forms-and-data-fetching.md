# Forms, Data Fetching & Streaming

Frosh embraces standard HTML forms, async Rust handlers, and streaming SSR — no client-side data-fetching boilerplate required.

## Data Fetching

A page is an `async` function on the server, so it can await what it needs before it returns its markup:

```rust
// src/routes/dashboard.rs
use frosh::prelude::*;

use crate::state::AppState;

struct Stats {
    active_users: u32,
}

async fn load_stats() -> Stats {
    // Ask your database here.
    Stats { active_users: 42 }
}

pub async fn page(_ctx: Context<AppState>) -> Element {
    let stats = load_stats().await;
    rsx! {
        Head { title { "Dashboard" } }
        p { "Active users: {stats.active_users}" }
    }
}
```

When the data decides whether there is a page at all, for example because nothing has that id, load it in a `get` handler, which can answer with an error or a redirect. See [Handler + Page route](routing.md#handler--page-route).

## Streaming SSR (`ctx.render_stream`)

When part of a page depends on a slow upstream query, send the outer shell immediately and stream resolved fragments out of order with `ctx.render_stream(|suspense| ...)`:

```rust
// src/routes/storefront.rs
use frosh::poem::Response;
use frosh::prelude::*;

use crate::state::AppState;

async fn load_recommendation() -> String {
    // A query that takes a while.
    "Tea".to_owned()
}

pub async fn get(ctx: Context<AppState>) -> Response {
    ctx.render_stream(|suspense| {
        let slow_widget = suspense.boundary(
            rsx! { span { class: "skeleton", "Loading recommendations..." } },
            async {
                let name = load_recommendation().await;
                rsx! { strong { "Recommended for you: {name}" } }
            },
        );

        rsx! {
            h1 { "Storefront" }
            {slow_widget}
        }
    })
}
```

Frosh streams the initial shell with the fallback HTML right away, then streams `<template>` chunks and tiny inline swap scripts as each async boundary resolves (automatically tagged with the request's CSP nonce when CSP is enabled).

A streamed page gets the same `_app.rs`, `_layout.rs`, partials and asset handling as `ctx.render`, and islands work on both sides of a boundary:

- Islands in the shell hydrate as soon as the shell arrives, without waiting for slow boundaries.
- Islands in a boundary hydrate when it arrives. If they share an `IslandSignal` with the shell, they pick up its current value.
- Client navigation (`f-client-nav`) to a streamed page waits for every boundary, then swaps in the finished content.
- A boundary's content can hold further boundaries: move `suspense.clone()` into the future and call `boundary` on it. They stream after the content that holds them.
- A boundary whose future panics, or that holds a component that fails outside of an [`ErrorBoundary`](error-pages.md#panics-and-failing-components), keeps its fallback, so write a fallback that also makes sense as a final state.

Await data in the handler or in the boundary's future, not in a component. The server does not wait for a component that suspends, such as one that calls `use_resource(...).suspend()?`, so a page or a shell with one fails with a `500` error, and a boundary with one keeps its fallback. Inside an island a component may suspend: the server sends its fallback, and the browser loads the data.

Put `<Head>` tags in the shell. The document head has already been sent by the time a boundary resolves, so `<Head>` inside one has no effect.

## HTML Forms & CSRF Protection

Handle standard HTML `POST` forms by exporting `pub async fn post(mut ctx: Context<S>)` in the same route file. When [CSRF middleware](../advanced/security.md#csrf-protection-csrf) is active, put a `CsrfInput` inside your form:

```rust
// src/routes/contact.rs
use std::collections::HashMap;

use frosh::poem::http::StatusCode;
use frosh::poem::{FromRequest, RequestBody, web::Form};
use frosh::prelude::*;

use crate::state::AppState;

async fn save_subscriber(email: &str) {
    tracing::info!("{email} subscribed");
}

pub async fn page(ctx: Context<AppState>) -> Element {
    let token = ctx.csrf_token().unwrap_or_default().to_owned();
    rsx! {
        form { method: "post", action: "/contact",
            CsrfInput { token }
            input { name: "email", r#type: "email", required: true }
            button { r#type: "submit", "Subscribe" }
        }
    }
}

pub async fn post(mut ctx: Context<AppState>) -> RouteResult {
    let mut body = RequestBody::new(ctx.req_mut().take_body());
    let Form(form) = Form::<HashMap<String, String>>::from_request(ctx.req(), &mut body).await?;
    let email = form.get("email").cloned().unwrap_or_default();
    save_subscriber(&email).await;
    Ok(ctx.redirect("/contact?subscribed=1", StatusCode::SEE_OTHER))
}
```

## Safe Redirects (`ctx.redirect`)

`ctx.redirect(path, status)` turns targets that would leave your site without saying so into `/`: protocol-relative ones (`//evil.example/bounce`), other schemes (`javascript:`), and malformed absolute URLs that a browser would repair (`https:evil.example`). A complete `http://` or `https://` URL is kept, so check the host yourself before you redirect to one a visitor supplied.

Non-ASCII letters and other characters that a URL cannot hold are percent-encoded, so `ctx.redirect("/søk", StatusCode::FOUND)` works as written. Encode a literal `%` yourself: existing escapes are left alone.
