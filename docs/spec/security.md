# Security & Normalization Middleware

> [spec:frosh:req:security.cors]
> `cors(CorsConfig)` MUST handle CORS preflight (`OPTIONS`) and standard
> requests via Poem, enforcing configured `origin`, `allow_headers`,
> `allow_methods`, `expose_headers`, `max_age`, and `credentials`.

> [spec:frosh:req:security.csrf]
> `csrf(CsrfConfig)` MUST reject cross-origin state-changing requests
> (`POST`, `PUT`, `PATCH`, `DELETE`) failing `Origin`, `Sec-Fetch-Site`,
> or CSRF token validation, and MUST provide form helpers
> (`ctx.csrf_token()` and `<CsrfInput />`) for HTML form submissions.

> [spec:frosh:req:security.csp]
> `csp(CspConfig)` MUST emit configured `Content-Security-Policy` (or
> `Content-Security-Policy-Report-Only`) headers and support per-request
> cryptographic nonces exposed via `ctx.csp_nonce()`.

> [spec:frosh:req:security.ip-filter]
> `ip_filter(IpFilterConfig)` MUST enforce IP and CIDR allowlist and
> denylist rules against the client IP resolved by `Context::info`,
> respecting `App::trust_proxy`.

> [spec:frosh:req:security.trailing-slashes]
> `trailing_slashes(TrailingSlash::Always | TrailingSlash::Never)` MUST
> redirect non-conforming URL paths (preserving query strings and
> exempting `/`) with `308 Permanent Redirect`.
