# Server-Side Rendering, Head & Streaming

## Core SSR Rendering

> [spec:frosh:def:ssr.http-errors]
> `HttpError`, `NotFoundError`, and `MethodNotAllowedError` are
> structured HTTP error types carrying an HTTP status code, display
> message, and optional source error, implementing
> `poem::error::ResponseError`.

> [spec:frosh:req:ssr.render-html+1]
> `Context::render` MUST render a Dioxus `Element` tree via `dioxus-ssr`,
> returning `Content-Type: text/html; charset=utf-8` with `200 OK` (or caller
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

> [spec:frosh:req:ssr.head-dedup+1]
> Server-side `<Head>` rendering MUST deduplicate the collected elements and
> inject them into `_app`'s `<head>`. Of elements with the same key, the
> inner or later one MUST replace the outer or earlier one. The key is the
> first of these that the element has: `<title>`, a `data-frosh-key` or
> `key` attribute, `id`, `<meta name>`, `<meta property>`,
> `<meta http-equiv>` other than a content security policy, and
> `<link rel="canonical">`. Of elements without a key that are equal, apart
> from their nonces, only the first MUST stay. Partial navigation and
> islands MUST go by the same keys.

> [spec:frosh:req:ssr.head-placement]
> On a page without a `<head>`, the tags of `<Head>` MUST go into one added
> right after the page's `<html>` tag. On a page without an `<html>` either,
> they MUST go after its doctype, or first when it has none.

> [spec:frosh:req:ssr.head-contents+1]
> A browser ends the `<head>` of a page at an element that does not belong
> there, such as `<form>` or `<div>`, and at text that is more than space. It
> puts that and the rest of the head into the body. The server MUST leave
> such an element or text of a `<Head>` out of the page and of the answer to
> a `Frosh-Partial` request, and MUST log an error that names the element or
> quotes the text. The rest of the head MUST be sent. An island that has the
> element in its `<Head>` MUST hydrate, and MAY add it in the browser.

> [spec:frosh:req:ssr.shell-head+1]
> The `<head>` that an app writes itself can also hold an element or text at
> which a browser ends it. The server MUST log an error that names it. When
> the page has a `<Head>`, the server MUST put such an element behind
> everything else in that head, and MUST leave the text out. Then the other
> head elements of the app and all of the `<Head>`s count, on a page that is
> loaded and after a client navigation.
>
> The comments in that head MUST stay where the app put them.

## Reading Rendered HTML

> [spec:frosh:req:ssr.html-scanning]
> A pass that reads or edits rendered HTML MUST find tags, attributes and
> comments where a browser's parser finds them, in any case and quoting, and
> MUST NOT take text for markup: not in an attribute's value, a comment, or
> the content of `<script>`, `<style>`, `<textarea>`, `<title>` and the
> other raw text elements. An edit MUST NOT let such text out as markup.

> [spec:frosh:req:ssr.balanced-templates]
> Slot snapshots, the content of streamed boundaries and head deltas travel
> in `<template>` elements. A stray `</template>` or an unclosed `<template>`
> in raw HTML MUST NOT end or extend such an element.

## Async Pages & Streaming

> [spec:frosh:req:ssr.async-pages]
> Page components MUST support asynchronous server-side data loading so
> route pages can await async operations directly during rendering.

> [spec:frosh:req:ssr.streaming-suspense]
> When a page contains `<Suspense>` boundaries over async server futures,
> the SSR renderer MUST support chunked streaming HTML responses that
> flush the initial shell immediately and stream resolved boundary
> replacements in completion order.

> [spec:frosh:req:ssr.streaming-pipeline]
> A streamed page's shell MUST pass through the same rendering steps as
> `Context::render`: `_app` and `_layout` wrappers, `Partial` markers,
> asset rewriting, active links, and the client boot loader. A
> `Frosh-Partial` request for it MUST receive the requested regions with
> every boundary resolved in place.

> [spec:frosh:req:ssr.streaming-islands]
> Islands in a streamed page's shell MUST hydrate without waiting for its
> boundaries. Islands in a boundary MUST carry ids unique to the page and
> their own props, and MUST hydrate once the boundary is in place.

> [spec:frosh:req:ssr.streaming-late-content]
> A boundary's content MUST replace its fallback wherever the page holds
> it, including the slots of islands that have not hydrated yet. Islands
> in a slot that was built with the shell MUST hydrate in the boundary
> that uses the slot. `f-client-nav` that only a boundary carries MUST
> enable client navigation, with hydration of the next page's islands. A
> boundary that fails MUST keep its fallback, on the page and in the
> response to a `Frosh-Partial` request. A shell island that fails to
> hydrate MUST NOT keep the islands of a boundary from hydrating.

> [spec:frosh:req:ssr.nested-boundaries+1]
> A boundary's future MAY create further boundaries in its content, to any
> depth. Each MUST have an id unique to the page, and its content MUST
> follow the content that holds its placeholder; a `Frosh-Partial`
> response MUST include them all. A boundary without a place on the page
> MUST NOT run. One created after its page was sent MUST keep its fallback
> and log an error. A boundary that its own content shows again, also by way
> of others, MUST show its fallback there.

> [spec:frosh:req:ssr.suspended-components]
> The server does not wait for a component that suspends, so it MUST NOT
> send a page that would show such a component's fallback for good. If a
> component suspends in a page rendered by `Context::render` or in the
> shell of a streamed page, the request MUST fail with a `500` error that
> names `render_stream`, reaches the app's error handler, and is logged. If
> it suspends in a boundary, the boundary MUST fail. Inside an island a
> component MAY suspend: its fallback is sent and the browser resolves it.

> [spec:frosh:req:ssr.failed-components+1]
> A page MUST NOT be sent with a gap where a component panicked or returned
> an error, or where an `Element` in its `rsx!` holds one, in an island or
> outside of one. Unless an `ErrorBoundary` takes the error, the request
> MUST fail with a `500` error, or with the status and message of the
> component's `HttpError`, that reaches the app's error handlers and is
> logged. If the component is in a boundary of a streamed page, the
> boundary MUST fail.

> [spec:frosh:req:ssr.error-boundaries+1]
> When a component in an `ErrorBoundary` fails on the server, the boundary's
> fallback MUST be in the HTML in place of the children, on a page, in a slot
> and in a boundary of a streamed page. The status MUST stay as it was and
> the error MUST be logged. The boundary MUST also take the errors of islands
> and of slots in it. An error in a fallback MUST go to the next boundary
> around it, and without one MUST fail the page. Nothing that belongs only to
> the replaced children MUST reach the browser, and islands in the fallback
> MUST hydrate. An island with such a boundary inside MUST hydrate too and
> show the fallback; one that cannot hydrate MUST keep the server's, whose
> islands MUST hydrate.

## Context-Aware RSX Layouts & Handler-Page Pairing

> [spec:frosh:req:ssr.context-layouts]
> `_app` and `_layout` hooks MUST support context-aware RSX functions
> receiving `(&Context<S>, Element)` so shells and layouts can read
> request state, URLs, and query parameters, emit `<Head>` tags, and
> render islands. Route modules defining both a `get` handler and a
> `page` component MUST allow the handler to populate request state and
> delegate rendering via `ctx.page()`, and `_error` handlers MUST
> receive middleware-populated state and render within active layouts.

## Markdown & Syntax Highlighting

> [spec:frosh:req:ssr.markdown]
> Frosh MUST provide a server-side Markdown pipeline backed by `markdawn`
> supporting YAML frontmatter extraction, deterministic Unicode heading
> slugification and nested table-of-contents extraction, Dioxus `Element`
> and HTML rendering, and tree-sitter syntax highlighting via `markdawn`'s
> `Highlighter`.

> [spec:frosh:req:ssr.markdown.optional+1]
> The Markdown pipeline MUST sit behind a `markdown` feature of `frosh-server`
> and of `frosh`, on by default. Without it, neither crate depends on
> `markdawn`, `ntreesitter-catalog`, `serde-saphyr`, or
> `unicode-normalization`, and neither exports the pipeline's types or
> functions, so an app that renders no Markdown builds without them.

> [spec:frosh:req:ssr.markdown.frontmatter-limits]
> Parsing frontmatter MUST fail with `MarkdownError::Frontmatter` when its
> YAML is longer than 64 KiB, nests more than 32 levels deep, or expands
> through aliases into more than 65,536 values or 1 MiB of text, so that an
> untrusted document cannot exhaust memory or CPU.
