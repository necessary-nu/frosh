# App Builder & Request Pipeline

> [spec:frosh:def:app.builder]
> `App<S>` is Frosh's programmatic application builder backed by Poem. It
> configures base path, proxy trust, middleware, route handlers, layouts,
> error handlers, sub-app mounts, a portless test client, and standalone
> HTTP serving.

> [spec:frosh:req:app.method-routing]
> `App` MUST support registering route handlers for `GET`, `POST`, `PUT`,
> `DELETE`, `HEAD`, and `ALL` on a path. When a `HEAD` request matches a
> path with a `GET` handler and no explicit `HEAD` handler, `App` MUST
> dispatch the `GET` handler and return its status and headers with an
> empty body. When a path matches at least one method but not the
> request's method, `App` MUST respond with `405 Method Not Allowed` and
> an `Allow` header listing the permitted methods.

> [spec:frosh:req:app.middleware-chain]
> Middleware registered via `App::use_middleware` MUST execute in
> registration order around matched route handlers, invoking `ctx.next()`
> to delegate downstream. Middleware MAY inspect or enrich request state
> before calling `ctx.next()` and MAY inspect, modify, or replace the
> returned response.

> [spec:frosh:req:app.test-client]
> `App::test_client` MUST exist only with the `test-client` feature of
> `frosh-server` and `frosh`, which is off by default, so that a production
> build does not compile Poem's test support. A project made by `frosh init`
> MUST enable the feature in its dev-dependencies and nowhere else.

> [spec:frosh:req:app.redirect-safety+1]
> `Context::redirect` MUST return the requested 3xx status code with a
> `Location` header, in which characters that a URI cannot hold, such as
> non-ASCII letters, are percent-encoded. Protocol-relative targets
> beginning with `//` MUST be collapsed to `/` so untrusted redirect paths
> cannot redirect off-origin. So MUST targets with another scheme than
> `http` or `https`, and malformed absolute URLs such as
> `https:host` that a browser would repair into an off-origin one. A
> well-formed absolute `http` or `https` URL MUST be kept.

## App Composition & Scoped Hooks

> [spec:frosh:req:app.base-path+1]
> `App::base_path` MUST prefix every registered route, file route and
> mounted sub-app with the normalized base path (stripping trailing slashes
> except `/`). A request outside that prefix MUST get `404 Not Found`
> before any middleware of the app runs. Middleware MUST see the path with
> the base path, handlers without it, and `static_files` MUST look a file
> up by what follows it. The base path of a mounted sub-app MUST count as
> part of the prefix it is mounted at.
>
> Every URL that Frosh writes into a page MUST start with the base path of
> the outermost app, exactly once: those of `asset` and `asset_srcset`,
> client boot scripts, WASM modules, JS island modules and preloads. A URL
> that an `<img>` has already MUST NOT get the prefix, and only one below
> the base path counts as a file of the app. Without a base path, or with
> `/`, URLs MUST stay as they are.

> [spec:frosh:req:app.trust-proxy+2]
> When `App::trust_proxy(true)` is enabled, `Context::info` MUST resolve
> client IP address and request scheme from `Forwarded`,
> `X-Forwarded-For`, and `X-Forwarded-Proto` headers, reading every line
> of each in order. The client is the nearest address, counted from the
> server, that is not private, loopback, link-local or carrier-grade NAT;
> if all are, it is the nearest one. The client's address MUST be unknown
> when a hop that is not an address comes first, or when `Forwarded` and
> `X-Forwarded-For` name different clients; the scheme is `https` when
> either family says so. When `false` (the default), `Context::info` MUST
> use the direct socket peer address and ignore forwarded proxy headers.
> An IPv4-mapped IPv6 address MUST be reported in its IPv4 form.
> A mounted sub-app MUST use the connection its outer app resolved, unless
> it enables `trust_proxy` itself.

> [spec:frosh:req:app.trusted-proxies]
> `App::trust_proxies(networks)` MUST make `Context::info` read the
> forwarded headers, in the way `App::trust_proxy(true)` does, only when
> the socket peer lies in one of `networks`. Any other request, one
> without a peer address included, MUST be reported with its direct peer
> address and scheme. Among the forwarded addresses, those in `networks`
> and no others are taken for proxies: a private address outside them is a
> client. The later of `trust_proxy` and `trust_proxies` wins, and a
> mounted sub-app that names proxies MUST resolve its own connection.

> [spec:frosh:req:app.mount-app]
> `App::mount_app(prefix, sub_app)` MUST mount a nested `App` at
> `prefix`, executing parent middleware before sub-app middleware while
> isolating the sub-app's layouts, routes, and error handlers under that
> prefix.

> [spec:frosh:req:app.route-ownership+1]
> `App` MUST choose who answers a request from its path alone and hand on
> the original request, with its unread body, peer address and connection
> upgrade. A registered route comes before a matching file route, and
> before a mounted sub-app if its pattern spells out the mount prefix in
> static segments. Of several registered patterns that match, the one that is
> more definite where they first differ comes first: text, then a regular
> expression, a parameter and a catch-all. An error from the chosen side,
> `404` and `405` included, MUST NOT send the request to another side.
> Building the `App` MUST fail for a malformed pattern, and for a mounted
> sub-app whose every path belongs to a route or to another sub-app.

> [spec:frosh:req:app.mount-fallthrough]
> Every other request under a mount prefix MUST pass the sub-app's
> middleware, whatever its headers. Inside it, the first of these that
> applies MUST answer: a matching route of the sub-app; the outer app's
> matching file route, if its pattern spells out the mount prefix in
> static segments; the sub-app's `not_found` handler; any other matching
> file route of the outer app. The outer app's file route MUST see the
> outer app's path, state, layouts and asset manifest.

> [spec:frosh:req:app.error-and-not-found+1]
> `App::on_error` MUST intercept errors raised by handlers and middleware
> and `App::not_found` MUST intercept unmatched paths, invoking the
> configured handlers before falling back to a default HTTP status
> response. Like a route's `_error` handler, they MUST run at the point
> where the error leaves the middleware chain, with the request and state
> that reached it, so that their response passes back through the
> middleware outside that point. An error they raise themselves MUST go
> to the outer app's handlers, if any, and MUST NOT come back to them.

> [spec:frosh:req:app.panics]
> A panic in a handler, a middleware, a page, a layout or an error handler
> MUST become a `500` error at the point of the middleware chain where it
> happened, and be answered as any other error is: by the handlers of that
> route or app, then by the outer app's, and by a plain `500` if none is
> left. Neither the error nor the response may hold the panic's message,
> which the panic hook prints. The log MUST name the method and path of the
> request and MUST NOT repeat the message. A panic MUST NOT change how later
> requests are answered, nor keep values of a request in memory. A boundary
> of a streamed page whose future panics MUST keep its fallback. None of
> this holds for a server built with `panic = "abort"`.

> [spec:frosh:sem:app.layout-hooks]
> Programmatic `App::app_wrapper` and `App::layout` hooks wrap rendered
> page output from outermost (`app_wrapper`) through registered `layout`
> functions in registration order, unless a route opts out via
> `RouteConfig`.

## Response Compression

> [spec:frosh:req:app.response-compression]
> As Deno does for Fresh, an `App` MUST compress a response body with
> brotli or gzip, whichever the request's `Accept-Encoding` prefers
> (brotli on a tie), when the response has a compressible `Content-Type`
> (`text/*`, JavaScript, JSON, XML, WASM, SVG and similar), a body, no
> `Content-Encoding`, no `Content-Range`, no `Cache-Control: no-transform`
> and no declared length under 64 bytes, and the request is not `HEAD`.
> A compressed response MUST drop `Content-Length` and weaken a strong
> `ETag`, and every such compressible response MUST carry
> `Vary: Accept-Encoding`. A body of unknown length MUST be flushed after
> each chunk so streamed HTML still arrives progressively. Only the
> outermost app compresses; `App::compression(false)` MUST disable it.

## Trailing Slash Canonicalization

> [spec:frosh:req:app.trailing-slashes+2]
> `trailing_slashes(mode)` middleware MUST canonicalize non-root request
> paths (defaulting to `308 Permanent Redirect` and configurable to
> `301 Moved Permanently` via `with_status`, preserving query strings) in
> `Always` or `Never` mode while skipping file paths (final segment
> containing `.`) and configured excluded prefixes (such as `/api/`). A
> path in its canonical form MUST match file routes, optional and nested
> ones included, and routes registered on the app or on a mounted sub-app,
> whether those were registered with a trailing slash or without, and
> their handlers MUST see the canonical URL. In a mounted sub-app it MUST
> redirect to the full path, mount prefix and base path included. Requests
> that name no path (`OPTIONS *`, `CONNECT`) MUST be left alone.
