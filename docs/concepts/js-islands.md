# JS/TS Islands & Server Bridge

When you need an existing JavaScript/TypeScript library (D3, Preact/React components, Web Components, CodeMirror, MapLibre, etc.), Frosh supports **JS/TS islands** directly alongside Rust islands — without forcing you to rewrite JS ecosystems in Rust.

## Client-Side JS/TS Islands (`<JsIsland>`)

Place modules in `js_islands/` at the root of your project (`.js`, `.mjs`, `.ts`, `.jsx`, `.tsx`), or in an [`_islands/` folder beside a route](islands.md#islands-beside-their-routes-_islands).

### Supported Adapters

Frosh automatically detects how to mount each module in `js_islands/`:

1. **Vanilla JS / Web Components:** Export `mount(el, props, ctx)` or a default function with the same parameters. It can return a cleanup function, or an object with [`update` and `unmount`](#new-props-after-a-navigation).
2. **Preact:** `.tsx` and `.jsx` modules that export a component are automatically wrapped in a Preact hydrate/render shim, unless they are for React.
3. **React:** `.tsx` and `.jsx` modules get a React hydrate/render shim if they import `react` or `react-dom`, or if their JSX is for React: by a `@jsxImportSource` comment, or by the setting in the project's `deno.json` or `tsconfig.json`.

Where that guess is wrong, a line `// @frosh-adapter react` at the top of the module decides it. The other names are `preact` and `vanilla`.

### Example: Vanilla / Web Component Island (`js_islands/Chart.ts`)

```ts
// js_islands/Chart.ts
export function mount(el: HTMLElement, props: { values: number[] }) {
  el.textContent = `Chart with ${props.values.length} points`;
  return () => {
    el.textContent = "";
  };
}
```

### Example: Preact Island (`js_islands/KeyboardPicker.tsx`)

```tsx
// js_islands/KeyboardPicker.tsx
import { useState } from "preact/hooks";

export default function KeyboardPicker({ layout }: { layout: string }) {
  const [active, setActive] = useState(layout);
  return <button onClick={() => setActive("alt")}>Layout: {active}</button>;
}
```

The bundler has to find Preact, and to know that the JSX is for it. With Deno, a `deno.json` in the project is enough. The last entry is only needed to render islands on the server:

```json
{
  "compilerOptions": {
    "jsx": "react-jsx",
    "jsxImportSource": "preact"
  },
  "imports": {
    "preact": "npm:preact@10",
    "preact/": "npm:/preact@10/",
    "preact-render-to-string": "npm:preact-render-to-string@6"
  }
}
```

With Bun or esbuild, list the packages in `package.json` and install them, and put the same `compilerOptions` into a `tsconfig.json`.

For React, set `jsxImportSource` to `react`. An app with islands of both kinds says it in each file instead, with these two comments at the top:

```tsx
// js_islands/Likes.tsx
/** @jsxRuntime automatic */
/** @jsxImportSource react */
import { useState } from "react";

export default function Likes({ count }: { count: number }) {
  const [likes, setLikes] = useState(count);
  return <button onClick={() => setLikes(likes + 1)}>{likes} likes</button>;
}
```

### New Props After a Navigation

An island with an `island_key` stays on the page when a [`<Partial>` swap](partials.md#keyed-island-state-preservation) brings the same island again. Return an object with both `update` and `unmount` to take the props of the new page:

```ts
// js_islands/LiveChart.ts
export function mount(el: HTMLElement, props: { values: number[] }) {
  const show = ({ values }: { values: number[] }) => {
    el.textContent = `Chart with ${values.length} points`;
  };
  show(props);
  return {
    update: show,
    unmount: () => {
      el.textContent = "";
    },
  };
}
```

Frosh calls `update` with all the props, and only if they differ from the last ones. The props can hold other signals than before, so subscribe again to those you use. An island that returns a cleanup function, or nothing, keeps the props it was mounted with.

Preact and React components need none of this: they render again with the new props and keep their state.

### Rendering `<JsIsland>` from Rust

```rust
// src/routes/keyboard.rs
use frosh::prelude::*;
use serde_json::json;

use crate::state::AppState;

pub async fn page(_ctx: Context<AppState>) -> Element {
    rsx! {
        JsIsland {
            module: "KeyboardPicker",
            props: json!({ "layout": "se" }),
            div { class: "loading", "Loading keyboard..." }
        }
    }
}
```

`<JsIsland>` props:

| Prop | Type | Purpose |
| --- | --- | --- |
| `module` | `String` | Path of the file in `js_islands/`, without its extension (e.g. `"KeyboardPicker"`). For a file in an `_islands/` folder, the folder's module name comes first (e.g. `"blog_islands/Chart"`) |
| `export` | `Option<String>` | Export name to invoke (`None` defaults to `mount` / `default`) |
| `props` | `serde_json::Value` | JSON props passed to the island (supports `IslandSignal`!) |
| `wrapper` | `Option<String>` | Custom HTML wrapper tag (defaults to `<frosh-js-island style="display:contents">`). It must be the lowercase name of an element that holds markup, as for [`#[island]`](islands.md#custom-wrapper-element-wrapper--); any other is logged as an error and the default is used |
| `island_key` | `Option<String>` | Key for preserving island state across `<Partial>` swaps |
| `ssr_html` | `Option<String>` | Optional server-rendered HTML inserted inside the island boundary |
| `children` | `Element` | Fallback RSX shown until the island mounts, when `ssr_html` is `None`. A Preact or React component replaces it; your own `mount` function has to clear it |

### JS Islands Inside Rust Islands

A Rust `#[island]` cannot render a `<JsIsland>` itself: the page fails with a `500` error, and the server's output names the module. Pass the JS island in a [`Slot`](islands.md#passing-server-rendered-children-slot--slotview) instead. It mounts when the Rust island shows the slot, and unmounts when the island hides it:

```rust
// src/islands/panel.rs
use frosh::prelude::*;

#[island]
pub fn Panel(body: Slot) -> Element {
    let mut open = use_signal(|| true);
    rsx! {
        button { onclick: move |_| open.toggle(), "Traffic" }
        if open() {
            SlotView { slot: body }
        }
    }
}
```

```rust,rsx
Panel {
    body: Slot::from_element(rsx! {
        JsIsland { module: "Chart", props: serde_json::json!({ "values": [1, 2, 3] }) }
    }),
}
```

### When an Island Fails

Each island mounts as soon as its own module has loaded. If a module does not load or its mount function throws, Frosh logs an error naming the island, leaves its server HTML in place, and mounts the others.

### Zero-WASM Guarantee

If a page renders **only** `<JsIsland>` components and zero Rust `#[island]` components, Frosh emits a lightweight JS-only boot script and downloads **0 KB of WASM**. Each JS island module is lazily fetched via `import()` only on pages that use it.

### Bundling

`frosh build` and `frosh dev` automatically discover and bundle `js_islands/` into hashed `/_frosh/js/<Name>.<hash>.js` assets using `JsBundler::Auto` (`deno bundle` → `bun build` → `esbuild` → copy ESM fallback), reading your `deno.json` / `package.json` import map if present.

## Bi-Directional WASM ↔ JS Signals

Pass an `IslandSignal<T>` inside `<JsIsland>` `props`, and both Rust WASM islands and JS islands stay synchronized without echo loops via `window.__froshSignals`. A signal that only JS islands use works too:

```rust
// src/routes/theme.rs
use frosh::prelude::*;
use serde_json::json;

use crate::islands::ThemeToggle;
use crate::state::AppState;

pub async fn page(_ctx: Context<AppState>) -> Element {
    let theme = IslandSignal::named("theme", "dark".to_owned());
    rsx! {
        ThemeToggle { theme: theme.clone() }
        JsIsland { module: "ThemedChart", props: json!({ "theme": theme }) }
    }
}
```

```rust
// src/islands/theme_toggle.rs
use frosh::prelude::*;

#[island]
pub fn ThemeToggle(theme: IslandSignal<String>) -> Element {
    let mut theme = theme.bind_signal();
    let other = if theme() == "dark" { "light" } else { "dark" };
    rsx! {
        button { onclick: move |_| theme.set(other.to_owned()), "Use the {other} theme" }
    }
}
```

Inside the JS island:

```ts
// js_islands/ThemedChart.ts
type Signal<T> = { get(): T; set(value: T): void; subscribe(f: (value: T) => void): () => void };
type Context = { signal<T>(ref: unknown): Signal<T> };

export function mount(el: HTMLElement, props: { theme: unknown }, ctx: Context) {
  const theme = ctx.signal<string>(props.theme);
  el.dataset.theme = theme.get();
  return theme.subscribe((value) => {
    el.dataset.theme = value;
  });
}
```

`ctx.signal` takes a signal from the props, or the name of one. `ctx.resolveSignals(props)` returns the props with every signal in them ready to use. Both work only on signals that an `IslandSignal` on the server or in a Rust island made. Other JSON stays what it is, even if a visitor wrote something that looks like a signal, so you can pass data you do not trust as props.

A signal that you have serialized yourself on the server, for example with `json!`, has an extra `$frosh_mark` field. Frosh uses it to recognize the signal and removes it from the page. Give such values to islands or to `JsBridge`, and do not send them to a visitor in HTML or JSON of your own.

## Server-Side JS Execution & SSR (`JsBridge`)

When a route needs to call an npm/JSR library on the server (e.g. fetching data, computing layouts, or server-rendering a Preact/React component for `<JsIsland ssr_html: ...>`), use `JsBridge` — a persistent, multiplexed NDJSON worker process with automatic runtime detection (`Deno` → `Bun` → `Node`), per-call timeouts, crash restarts, and least-privilege Deno permissions:

```rust
// src/state.rs
use std::time::Duration;

use frosh::prelude::*;

#[derive(Clone)]
pub struct AppState {
    pub js: JsBridge,
}

impl Default for AppState {
    fn default() -> Self {
        let config = JsBridgeConfig::for_project(".")
            .allow_net(["api.example.com"])
            .call_timeout(Duration::from_secs(10));
        Self {
            js: JsBridge::new(config),
        }
    }
}
```

```rust
// src/routes/server_js.rs
use frosh::poem::error::InternalServerError;
use frosh::prelude::*;
use serde_json::json;

use crate::state::AppState;

pub async fn get(ctx: Context<AppState>) -> RouteResult {
    let js = &ctx.state().js;

    // Call an exported function with a list of arguments.
    let total: f64 = js
        .call("./js/prices.ts", "total", json!([[1.5, 2.5]]))
        .await
        .map_err(InternalServerError)?;

    // Read an exported value.
    let currency: String = js
        .get("./js/prices.ts", "currency")
        .await
        .map_err(InternalServerError)?;

    // Render a component to HTML, for `ssr_html`.
    let props = json!({ "layout": "se" });
    let html = js
        .render_island(
            "./js_islands/KeyboardPicker.tsx",
            Some("default"),
            &props,
            JsRenderFramework::Preact,
        )
        .await
        .map_err(InternalServerError)?;

    Ok(ctx.render(rsx! {
        p { "Total: {total} {currency}" }
        JsIsland { module: "KeyboardPicker", props, ssr_html: Some(html) }
    }))
}
```

```ts
// js/prices.ts
export const currency = "SEK";

export function total(prices: number[]) {
  return prices.reduce((sum, price) => sum + price, 0);
}
```

A module can be a file of your project, as here, or a package such as `"@my-org/pkg"`.

`JsBridge::new` starts nothing: the worker process launches on the first call. A `JsBridge` is cheap to clone and its clones share one worker, which is why it belongs in `AppState`.

Modules may write to stdout and stderr: the output goes to the log at debug level, under the target `frosh::js_bridge`. An exception in a module comes back as `JsBridgeError::Remote` with its message, and its stack trace goes to the log as a warning. A reply can be up to 64 MiB.

If a call exceeds `call_timeout`, the worker is checked. If it still answers, the call was only slow, and its other calls carry on. If not, for example because a module is stuck in a loop, the worker is replaced; the replacement starts with fresh module state, and other calls in the old worker fail. A worker that exits is also replaced, up to `max_restarts` times in a row without a call that completes.

### Runtimes and npm Packages

Packages resolve from the project directory you pass to `for_project`: its `node_modules` and those of its parent directories, as in a workspace. Rendering needs the framework's server renderer installed there: `preact` and `preact-render-to-string`, or `react` and `react-dom`.

| | Deno | Bun | Node |
| --- | --- | --- | --- |
| npm packages from `node_modules` | Yes | Yes | Yes |
| `npm:` and `jsr:` specifiers | Yes | No | No |
| Import map in `deno.json` | Yes | No | No |
| `.tsx` / `.jsx` modules | Yes | Yes | No |
| Restricted file and network access | Yes | No | No |
| Child processes | No | Yes | Yes |

`allow_net`, `allow_read` and `deno_config` need Deno. If you set one and Deno is not installed, calls fail instead of falling back to a runtime that would ignore it. Choose `.runtime(JsRuntime::Bun)` or `.runtime(JsRuntime::Node)` to opt out of the restrictions. Deno's permission lists cannot hold a comma, so calls also fail if an entry or the project path has one.

On Deno, `npm:` specifiers work whether or not your `package.json` lists them. Next to a `node_modules` directory, `JsBridge` reads a module's imports before it first loads and installs the packages your project lacks into a temporary directory of its own, so the first call to such a module needs access to the npm registry or to Deno's cache. It cannot see a specifier your code builds at run time: list those packages in `package.json`. If the project has a `deno.json`, Deno's own rules apply instead: in a project that also has a `package.json`, list and install every npm package there.
