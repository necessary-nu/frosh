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
use frosh::prelude::*;
use crate::state::AppState;

pub fn app_wrapper(ctx: &Context<AppState>, children: Element) -> Element {
    let lang = &ctx.state().lang;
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
use frosh::prelude::*;
use crate::components::{Footer, Navbar};
use crate::state::AppState;

pub fn layout(ctx: &Context<AppState>, children: Element) -> Element {
    let path = ctx.url().path().to_owned();

    rsx! {
        div { class: "site-shell",
            Navbar { current_path: path }
            main { {children} }
            Footer {}
        }
    }
}
```

Layouts nest automatically following your directory tree:

- `routes/_layout.rs` wraps everything under `/`
- `routes/docs/_layout.rs` wraps everything under `/docs/*` inside `routes/_layout.rs`

`_app.rs` and `_layout.rs` may also re-export the function by name (`pub use crate::shell::layout;`), or export one that takes and returns rendered HTML (`pub fn layout(inner: String) -> String`). `frosh gen` fails when either file does not export its function.

## Opting Out of Wrappers or Layouts

Export `pub fn config() -> RouteConfig` in a route file to skip either the app wrapper or inherited layouts:

```rust
use frosh::prelude::*;

pub fn config() -> RouteConfig {
    RouteConfig {
        route_override: None,
        skip_app_wrapper: false,
        skip_inherited_layouts: true,
    }
}
```

## Programmatic Wrappers & Layouts

When configuring `App<S>` programmatically, use `.rsx_app_wrapper(...)` / `.rsx_layout(...)` for Dioxus RSX wrappers with `&Context<S>` access, or `.app_wrapper(...)` / `.layout(...)` for string-based wrappers:

```rust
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
