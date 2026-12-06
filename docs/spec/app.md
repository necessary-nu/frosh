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

> [spec:frosh:req:app.redirect-safety]
> `Context::redirect` MUST return the requested 3xx status code with a
> `Location` header. Protocol-relative targets beginning with `//` MUST be
> collapsed to `/` so untrusted redirect paths cannot redirect off-origin.
