# App Wrapper & Layouts

Frosh renders pages inside a nested hierarchy of wrappers, from outermost to innermost:

```text
_app.rs  →  root _layout.rs  →  nested _layout.rs  →  route page
```

All wrappers run **only on the server** — they are never shipped to the client WASM bundle.

## App Wrapper (`_app.rs`)

Create `routes/_app.rs` (or `src/routes/_app.rs`) and export `pub fn app_wrapper(ctx: &Context<S>, children: Element) -> Element` to define the outer HTML document shell.

Use the `<Document>` component to emit `<!DOCTYPE html><html lang=... dir=... class=...>`:

```rust
// src/routes/_app.rs
use frosh::prelude::*;

use crate::state::AppState;

pub fn app_wrapper(ctx: &Context<AppState>, children: Element) -> Element {
    let lang = ctx.param("lang").unwrap_or("en");
    let dir = if lang == "yi" { "rtl" } else { "ltr" };
    let styles_href = ctx.asset("/styles.css");

    rsx! {
        Document { lang: "{lang}", dir: "{dir}",
            head {
                meta { charset: "utf-8" }
                meta { name: "viewport", content: "width=device-width, initial-scale=1.0" }
                title { "My App" }
                link { rel: "stylesheet", href: "{styles_href}" }
            }
            body {
                {children}
            }
        }
    }
}
```

Any `<Head>` elements rendered by layouts or pages are automatically hoisted into `<head>`, deduplicating `<title>`, `<meta name/property/http-equiv>`, and `<link rel="canonical">`.

## Layouts (`_layout.rs`)

Create `_layout.rs` in any routes directory to wrap all routes in that directory and its subdirectories. Export `pub fn layout(ctx: &Context<S>, children: Element) -> Element`:

```rust
// src/routes/_layout.rs
use frosh::prelude::*;

use crate::state::AppState;

pub fn layout(ctx: &Context<AppState>, children: Element) -> Element {
    let path = ctx.url().path();

    rsx! {
        header {
            nav {
                a { href: "/", "Home" }
                a { href: "/docs", "Docs" }
            }
        }
        main { {children} }
        footer { "You are at {path}" }
    }
}
```

Layouts nest automatically following your directory tree:

- `routes/_layout.rs` wraps everything under `/`
- `routes/docs/_layout.rs` wraps everything under `/docs/*` inside `routes/_layout.rs`

`_app.rs` and `_layout.rs` may also re-export the function by name (`pub use crate::shell::layout;`), or export one that takes and returns rendered HTML (`pub fn layout(inner: String) -> String`). `frosh gen` fails when either file does not export its function.

## Opting Out of Wrappers or Layouts

A route file can export `pub fn config() -> RouteConfig` to render without the app wrapper, without the layouts it would inherit, or without either. See [Route Configuration](routing.md#route-configuration-routeconfig).

## Programmatic Wrappers & Layouts

When configuring `App<S>` programmatically, use `.rsx_app_wrapper(...)` / `.rsx_layout(...)` for Dioxus RSX wrappers with `&Context<S>` access, or `.app_wrapper(...)` / `.layout(...)` for string-based wrappers:

```rust,fragment
let app = App::<AppState>::new()
    .rsx_app_wrapper(|ctx, children| {
        let css = ctx.asset("/styles.css");
        rsx! {
            Document { lang: "en",
                head {
                    title { "My App" }
                    link { rel: "stylesheet", href: "{css}" }
                }
                body { {children} }
            }
        }
    })
    .rsx_layout(|_ctx, children| {
        rsx! { div { class: "container", {children} } }
    });
```
