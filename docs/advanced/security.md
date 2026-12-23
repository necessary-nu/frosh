# Security Middleware

Frosh ships built-in, zero-boilerplate security middleware modeled on Fresh 2's built-in plugins. Register any combination on `App<S>` using `.with(...)`.

## CORS (`cors`)

```rust
use frosh::poem::http::Method;
use frosh::prelude::*;

let app = App::<AppState>::new().with(cors(
    CorsConfig::default()
        .allow_origin("https://app.example.com")
        .allow_methods([Method::GET, Method::POST])
        .allow_headers(["content-type", "authorization"])
        .expose_headers(["x-request-id"])
        .max_age(3600)
        .allow_credentials(true),
));
```

A listed origin gets its preflight `OPTIONS` requests answered and `Access-Control-Allow-*` headers on every response, errors included. `Vary: Origin` is added so that caches keep the responses apart.

- With no `allow_origin`, no other site gets access. `allow_origin("*")` lets every site read responses that need no credentials.
- Requests from other origins, your own pages included, are served normally, only without CORS headers: the browser then keeps the response from the page that asked. CORS does not stop a request from being carried out; [`csrf`](#csrf-protection-csrf) does.
- Without `allow_methods`, preflights allow `GET`, `HEAD`, `POST`, `PUT`, `PATCH` and `DELETE`; without `allow_headers`, any header the browser asks for. Preflights are cached for a day unless `max_age` says otherwise.
- `cors` panics while the app is being built if the configuration cannot work: `allow_credentials(true)` without naming each trusted site, an origin with a path, upper case or a `*.` pattern, or an invalid header name.

## Content Security Policy (`csp`)

Supports per-request cryptographic nonces via the `{nonce}` placeholder:

```rust
let app = App::<AppState>::new().with(csp(
    CspConfig::new(
        "default-src 'self'; script-src 'self' 'wasm-unsafe-eval' 'nonce-{nonce}'; style-src 'self' 'unsafe-inline'",
    )
    .report_only(false),
));
```

- The policy may span several lines; it is sent on one. `csp` panics while the app is being built if the policy contains a character that headers cannot carry, such as a curly quote.
- Every request receives a fresh nonce accessible via `ctx.csp_nonce()`.
- Policies add up. When a mounted sub-app, or a second `csp` with `.report_only(true)`, has its own policy, the browser gets all of them with the same nonce, and enforces each one. A sub-app can therefore tighten the outer app's policy but not loosen it.
- Frosh automatically injects `nonce="..."` into its own WASM/JS boot scripts and streaming SSR swap scripts.
- Include `'wasm-unsafe-eval'` in `script-src` when serving pages with Rust/WASM islands.

## CSRF Protection (`csrf`)

Protects state-changing requests (every method but `GET`, `HEAD`, `OPTIONS` and `TRACE`) via `Origin` / `Sec-Fetch-Site` verification and optional double-submit tokens:

```rust
let app = App::<AppState>::new().with(csrf(
    CsrfConfig::default()
        .allow_origin("https://example.com")
        .require_token(true),
));
```

In your form component, render the hidden `<CsrfInput>` field using `ctx.csrf_token()`:

```rust
let token = ctx.csrf_token().unwrap_or_default().to_owned();
rsx! {
    form { method: "post", action: "/submit",
        CsrfInput { token }
        button { r#type: "submit", "Submit" }
    }
}
```

With `require_token(true)`, the token is read from the `x-csrf-token` header or, without that header, from the `<CsrfInput>` field of a urlencoded or multipart form. Only the first 1 MiB of the body is searched, so put `<CsrfInput>` before file inputs and long text fields. Your handler still receives the whole body.

The token cookie is set on the first response that is not offered to shared caches (`Cache-Control: public` or `s-maxage`), since a cache would hand one visitor's token to everyone. For the same reason, do not mark a page that shows a token as public.

`ctx.csrf_token()` is a masked copy of what the cookie holds. Its text differs in every response, so the size of a compressed page that also echoes user input cannot reveal it. All of a visitor's tokens stay valid for as long as their cookie does, in every tab and on every server behind a load balancer. In your own tests, send back the cookie from `Set-Cookie`, not the token from the page.

On a site that is only served over HTTPS, you can give the cookie a `__Host-` prefix. Browsers then refuse to let another subdomain set it, which matters if you `allow_origin` one:

```rust
let config = CsrfConfig {
    cookie_name: "__Host-csrf".to_owned(),
    ..CsrfConfig::default()
};
```

Browsers drop such a cookie on plain HTTP; Chrome makes an exception for `localhost`. After a change of name, every visitor gets a new cookie, and forms they already have open fail once.

## IP CIDR Filtering (`ip_filter`) & Proxy Trust

Restrict access by IPv4/IPv6 CIDR ranges with `IpFilterConfig` and `IpNet`:

```rust
let filter = IpFilterConfig::default()
    .allow("10.0.0.0/8".parse::<IpNet>().unwrap())
    .deny("10.0.0.42/32".parse::<IpNet>().unwrap());

let app = App::<AppState>::new()
    .trust_proxy(true) // Honor X-Forwarded-For / Forwarded when behind a reverse proxy
    .with(ip_filter(filter));
```

- IPv4 rules also cover IPv4 clients of a dual-stack listener such as `[::]:8000`, which arrive as `::ffff:a.b.c.d`. IPv6 rules, `::/0` included, match IPv6 clients only.
- A client whose address is unknown gets `403`, even from a filter that only denies. That happens on a Unix socket without `trust_proxy`, and in `test_client()` requests that send no `X-Forwarded-For`.

With `trust_proxy(true)`, `ctx.info()` takes the client's address and scheme from the proxy's headers:

- `X-Forwarded-For` and `Forwarded` are read from right to left, over all their lines. Private, loopback, link-local and carrier-grade NAT (`100.64.0.0/10`) addresses are taken for your own proxies and skipped, so a client that itself has such an address can pretend to be another.
- The address is unknown (`None`) if a proxy recorded something other than an address, or if the two headers name different clients. Have your proxy remove the header it does not write, or any client can make its own address unknown by sending it.
- Never enable `trust_proxy` for a server that clients can reach without the proxy.
- A mounted app uses the client address and scheme its outer app resolved, so `.trust_proxy(true)` belongs on the outermost app.

## Trailing-Slash Canonicalization (`trailing_slashes`)

Enforce consistent URLs with permanent (`308`) or custom redirects:

```rust
let app = App::<AppState>::new().with(
    trailing_slashes(TrailingSlash::Always)
        .skip_files(true)         // Do not append `/` to `/styles.css` or `/favicon.svg`
        .exclude_prefix("/api/"), // Leave API routes untouched
);
```

Choose `TrailingSlash::Always` (`/about/`), `TrailingSlash::Never` (`/about`), and another status with `.with_status(StatusCode::MOVED_PERMANENTLY)`. In a mounted sub-app, prefixes are matched against the path inside the mount, and redirects keep the mount prefix.
