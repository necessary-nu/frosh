# Kitchen-Sink Parity Suite

> [spec:frosh:req:kitchen-sink.fresh2-parity]
> `examples/kitchen-sink` and its automated test suite MUST verify every
> Fresh 2 parity capability end-to-end: programmatic `App` composition
> and file-based routing, `_app`/`_layout`/`_middleware`/`_error`, sync
> and async streaming SSR, `<Head>` deduplication, Dioxus island
> hydration with `serde` props, `Slot` children, nested islands, and
> shared `IslandSignal` state, `<Partial>` and `f-client-nav` with
> `key`-based island reconciliation, `static/` and `asset()` locking,
> security middleware, WebSockets, OpenTelemetry, and standalone release
> packaging.

> [spec:frosh:req:kitchen-sink.browser-e2e]
> `examples/kitchen-sink` MUST wire its routes through auto-generated
> `build_fs_router()`, compile its real `wasm32` island bundle via
> `frosh build`, serve the built application, and pass an automated
> headless browser end-to-end test verifying live island click hydration,
> cross-island `IslandSignal` reactivity, `Slot` revival with nested
> island interactivity, custom `tbody` wrapper preservation, and
> `f-client-nav` partial swaps with zero uncaught browser errors.
