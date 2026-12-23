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

Handles preflight `OPTIONS` requests and sets `Access-Control-Allow-*` + `Vary: Origin` headers automatically.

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

- Every request receives a fresh nonce accessible via `ctx.csp_nonce()`.
- Frosh automatically injects `nonce="..."` into its own WASM/JS boot scripts and streaming SSR swap scripts.
- Include `'wasm-unsafe-eval'` in `script-src` when serving pages with Rust/WASM islands.

## CSRF Protection (`csrf`)

Protects state-changing requests (`POST`, `PUT`, `PATCH`, `DELETE`) via `Origin` / `Sec-Fetch-Site` verification and optional double-submit tokens:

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

## Trailing-Slash Canonicalization (`trailing_slashes`)

Enforce consistent URLs with permanent (`301`) or custom redirects:

```rust
let app = App::<AppState>::new().with(
    trailing_slashes(TrailingSlash::Always)
        .skip_files(true)         // Do not append `/` to `/styles.css` or `/favicon.svg`
        .exclude_prefix("/api/"), // Leave API routes untouched
);
```

Choose `TrailingSlash::Always` (`/about/`), `TrailingSlash::Never` (`/about`), or `.with_status(StatusCode::PERMANENT_REDIRECT)`.
