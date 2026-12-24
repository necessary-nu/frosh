# Security & Normalization Middleware

> [spec:frosh:req:security.cors+1]
> `cors(CorsConfig)` MUST answer a CORS preflight (an `OPTIONS` request
> with `Origin` and `Access-Control-Request-Method`) from an origin listed
> with `allow_origin`, and MUST add CORS headers to every other response
> to such an origin, enforcing the configured `allow_headers`,
> `allow_methods`, `expose_headers`, `max_age`, and `credentials`. `*`
> lists every origin; with no origin listed there is no cross-origin
> access. A request from an origin that is not listed, the app's own
> included, MUST reach its handler and get its ordinary response without
> CORS headers. `App::not_found` and `App::on_error` MUST keep answering
> requests that carry an `Origin`, and `Vary` MUST be appended to, never
> replaced. Building the middleware MUST fail when credentials are allowed
> for `*`, for `null` or without a listed origin, and when an origin or a
> header name is one no browser can send.

> [spec:frosh:req:security.csrf+4]
> `csrf(CsrfConfig)` MUST reject cross-origin state-changing requests
> (any method but `GET`, `HEAD`, `OPTIONS` and `TRACE`) failing `Origin`,
> `Sec-Fetch-Site`, or CSRF token validation, and MUST provide form
> helpers (`ctx.csrf_token()` and `<CsrfInput />`) for HTML form
> submissions. A required token MUST be accepted from the configured
> header, and without that header from the `<CsrfInput />` field of a
> urlencoded or multipart form, whose body the handler MUST still be able
> to read in full. A request's own site is the authority of its URI, which
> HTTP/2 sends in place of `Host`, or else its `Host`. An `Origin`,
> `Referer` or `Sec-Fetch-Site` header that is repeated or is not ASCII
> MUST be refused, not taken for absent. `Context::upgrade` MUST judge the
> `Origin` of a WebSocket handshake in the same way. The token cookie
> holds a secret; one that frosh did not issue counts as absent.
> `ctx.csrf_token()` MUST return the secret masked, with a text
> that differs in every response, and every such token MUST be accepted
> for as long as the cookie holds that secret, without state on the
> server. The unmasked secret MUST be accepted as well. The cookie MUST
> NOT be set on a response whose `Cache-Control` offers it to shared
> caches (`public` or `s-maxage`), and MUST be `Secure` when its name has
> a `__Host-` or `__Secure-` prefix.

> [spec:frosh:req:security.csp+2]
> `csp(CspConfig)` MUST emit configured `Content-Security-Policy` (or
> `Content-Security-Policy-Report-Only`) headers and support per-request
> cryptographic nonces exposed via `ctx.csp_nonce()`. A policy written
> over several lines MUST be sent as one, and building the middleware
> MUST fail when a policy cannot be sent as a header value. When several
> policies meet on one response, as with a mounted sub-app that has its
> own, all of them MUST be sent and name the same nonce.

> [spec:frosh:req:security.ip-filter+1]
> `ip_filter(IpFilterConfig)` MUST enforce IP and CIDR allowlist and
> denylist rules against the client IP resolved by `Context::info`,
> respecting `App::trust_proxy`. An IPv4-mapped IPv6 address
> (`::ffff:a.b.c.d`), in a rule or as the client, MUST be judged as the
> IPv4 address it carries, and a client whose address is unknown MUST be
> refused by an allowlist and by a denylist.

> [spec:frosh:req:security.user-html]
> An app can render HTML from its users that keeps `id` attributes,
> `<template>` elements, and any text in attributes. The client MUST take
> page state, slot templates, head deltas, partial regions, streamed content
> and the handles its scripts share only from what the server wrote for
> them, and MUST NOT let such HTML stand in for any of these. A JavaScript
> island MUST NOT load a module from another origin.

> [spec:frosh:req:security.forged-markers+1]
> Raw HTML in a rendered page can hold every attribute, element and comment
> that Frosh writes itself, and so can the strings of an `app_wrapper`, a
> `layout` and `ctx.render_html`. The server MUST treat as islands, slots,
> `<Partial>` regions, `<Head>` elements, streamed boundaries and `<Document>`
> only what its own components rendered in the same response, also after a
> layout has moved or repeated it. It MUST send the look-alikes in a form
> that neither the client runtime nor the WASM module takes for Frosh's, and
> leave the rest of the HTML as it is.

> [spec:frosh:req:security.inserted-html]
> HTML that an island, or a script, puts on the page after Frosh has started
> there can hold the same. Neither the client runtime nor the WASM module may
> take any of it for an island, a slot, a slot's template, a `<Partial>`
> region, the head of an island or a fallback. Only what arrived from the
> server counts as such: the page itself, streamed boundaries, responses to
> client navigation, and what the client copied from their slots.

> [spec:frosh:req:security.event-ids]
> HTML from a user can also hold the attribute by which Dioxus finds the
> handlers of an event. An event on such HTML in an island, or in a slot of
> one, MUST run the handlers of the elements around it and no others.

> [spec:frosh:req:security.trailing-slashes]
> `trailing_slashes(TrailingSlash::Always | TrailingSlash::Never)` MUST
> redirect non-conforming URL paths (preserving query strings and
> exempting `/`) with `308 Permanent Redirect`.
