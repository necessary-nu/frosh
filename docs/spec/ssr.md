# Server-Side Rendering, Head & Streaming

## Core SSR Rendering

> [spec:frosh:def:ssr.http-errors]
> `HttpError`, `NotFoundError`, and `MethodNotAllowedError` are
> structured HTTP error types carrying an HTTP status code, display
> message, and optional source error, implementing
> `poem::error::ResponseError`.

> [spec:frosh:req:ssr.render-html]
> `Context::render` MUST render a Dioxus `Element` tree via `dioxus-ssr`
> with `pre_render = false` outside islands, returning
> `Content-Type: text/html; charset=utf-8` with `200 OK` (or caller
> status and header overrides). Pages with no islands and no
> `f-client-nav` opt-in MUST emit zero script or WASM tags.

> [spec:frosh:req:ssr.shell-and-layouts]
> Page rendering MUST compose the active `_app` shell, inherited
> `_layout` wrappers from outermost to innermost, and the page body,
> honoring `RouteConfig` opt-outs (`skip_app_wrapper`,
> `skip_inherited_layouts`). Error responses rendered through `_error`
> MUST preserve the error's HTTP status code.

## Document Head

> [spec:frosh:def:ssr.head-component]
> `<Head>` is a Frosh component that collects document metadata elements
> (`<title>`, `<meta>`, `<link>`, `<style>`, `<script>`) from layouts,
> pages, and child components for injection into the HTML `<head>`.

> [spec:frosh:req:ssr.head-dedup]
> Server-side `<Head>` rendering MUST deduplicate collected elements by
> `<title>`, explicit `key`, `id`, `<meta name>`, `<meta property>`, and
> `<link rel="canonical">`, letting inner or later declarations replace
> outer or earlier ones, and MUST inject the deduplicated tags into
> `_app`'s `<head>`.

## Async Pages & Streaming

> [spec:frosh:req:ssr.async-pages]
> Page components MUST support asynchronous server-side data loading so
> route pages can await async operations directly during rendering.

> [spec:frosh:req:ssr.streaming-suspense]
> When a page contains `<Suspense>` boundaries over async server futures,
> the SSR renderer MUST support chunked streaming HTML responses that
> flush the initial shell immediately and stream resolved boundary
> replacements in completion order.
