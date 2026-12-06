# Islands & Client Hydration

## Island Macro, Discovery & SSR Boundary

> [spec:frosh:def:islands.attribute]
> `#[island]` is a procedural macro marking a Dioxus component as an
> interactive client hydration boundary compiled for both native SSR and
> `wasm32` client targets. It accepts an optional `wrapper = "<tag>"`
> parameter for HTML contexts (such as tables or SVG) where custom
> elements are invalid.

> [spec:frosh:req:islands.discovery]
> `frosh-build` MUST auto-discover island modules under `islands/**` and
> co-located `routes/**/_islands/**` (supporting both `snake_case` and
> `PascalCase` filenames and component names) and emit a compiled island
> registry manifest.

> [spec:frosh:req:islands.ssr-boundary]
> When rendering an outermost `#[island]` on the server, Frosh MUST render
> an isolated Dioxus `VirtualDom` with `dioxus-ssr` `pre_render = true`,
> wrap the output in `<frosh-island data-frosh-island="<name>" data-frosh-id="<id>" style="display:contents">`
> (or the configured `wrapper` element), and serialize all `serde` props
> into the page's `__FROSH_STATE__` JSON payload.

> [spec:frosh:req:islands.outermost-nesting]
> When an `#[island]` directly renders another `#[island]` inside its own
> component body, the server MUST render the inner island as an ordinary
> child inside the outer island's `VirtualDom` without emitting a nested
> `<frosh-island>` hydration boundary.

> [spec:frosh:def:islands.is-browser]
> `IS_BROWSER` is a compile-time `bool` constant equal to `true` on
> `wasm32` client targets and `false` on native server targets.

## Client Hydration & Runtime Head

> [spec:frosh:req:islands.real-hydration]
> On `wasm32` client targets, `frosh-client` MUST locate every
> `<frosh-island>` mount element in the DOM, deserialize its props from
> `__FROSH_STATE__`, and hydrate it in place via
> `dioxus_web::Config::new().rootelement(el).hydrate(true)` without
> discarding and recreating the server-rendered DOM nodes.

> [spec:frosh:req:islands.client-head]
> Rendering `<Head>` inside a hydrated island on the client MUST apply
> metadata mutations to `document.head` at runtime using the same
> deduplication rules as server-side `<Head>` rendering.

## Server-Rendered Slots

> [spec:frosh:def:islands.slot-type]
> `Slot` is an island prop type carrying server-rendered RSX children
> whose Rust component code is excluded from the `wasm32` client bundle.

> [spec:frosh:req:islands.slot-reviver]
> On the server, `Slot` props MUST render their child `Element` tree
> inline within the island HTML and emit a `<template data-frosh-slot="<id>">`
> snapshot while recursively discovering nested islands inside the slot.
> On the client, hydrating the island MUST revive the server-rendered slot
> DOM nodes into place and hydrate any nested `<frosh-island>` elements
> contained within them.

## Cross-Island Signals & Control Flow

> [spec:frosh:def:islands.shared-signal]
> `IslandSignal<T>` is a serializable reactive signal handle carrying a
> page-scoped signal identifier and a `serde`-serializable initial value.

> [spec:frosh:req:islands.signal-sync]
> When the same `IslandSignal<T>` is passed to multiple islands on a
> page, the server MUST serialize its initial value once under
> `__FROSH_STATE__.signals`, and client hydration MUST bind every
> referencing island to the same live Dioxus `Signal<T>` instance so
> mutations propagate reactively across islands.

> [spec:frosh:def:islands.control-flow-helpers]
> `<If>` and `<Each>` are built-in reactive helper islands that subscribe
> to `IslandSignal` state to conditionally render or iterate client UI.

## Client Bootstrap & Partial Hydration Bridge

> [spec:frosh:req:islands.client-boot]
> `frosh-build` MUST generate a `wasm32` island registry bootstrap and
> `wasm-bindgen` entrypoints that hydrate the initial document and expose
> `window.__froshHydrateRoot` to `js/runtime.js` for partial swaps; SSR
> MUST automatically inject the `<script type="module">` client boot
> loader (carrying the CSP nonce when present) on pages with islands or
> `f-client-nav`, while omitting scripts on purely static pages.
