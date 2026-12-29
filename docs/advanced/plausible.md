# Plausible Analytics (`frosh-plausible`)

`frosh-plausible` is a standalone server-side crate for [Plausible Analytics](https://plausible.io) with an optional first-party proxy. It preserves Plausible's cookieless GDPR posture, tracks no-JS visitors from the server, deduplicates server- and client-side pageviews in memory, and proxies Plausible's script and event endpoint under paths you choose.

## Setup

Add `frosh-plausible` to your app's server-only dependencies:

```toml
[target.'cfg(not(target_arch = "wasm32"))'.dependencies]
frosh-plausible = "0.1"
```

Pick non-obvious paths for the proxied script and event endpoint. Words such as `plausible`, `analytics`, `stats`, and `tracking` appear on public ad-blocker lists, so prefer short neutral paths like `/a/s.js`, `/a/e`, and `/a/o`. Copy your site's upstream script URL (for example `https://plausible.io/js/pa-7f3c92.js`) from the Plausible dashboard.

Install the proxy routes and middleware on your `App`:

```rust,fragment
use frosh_plausible::{AppPlausibleExt, IpHeaders, PlausibleConfig};

let app = App::<AppState>::new()
    .with_plausible(
        PlausibleConfig::new("example.com")
            .upstream_script_url("https://plausible.io/js/pa-7f3c92.js")
            .script_path("/a/s.js")
            .event_path("/a/e")
            .outbound_path("/a/o")
            .ip_headers(IpHeaders::CLOUDFLARE),
    )
    .fs_routes(build_fs_router());
```

If you also use `trailing_slashes(TrailingSlash::Always)`, exclude your proxy prefix (for example `.exclude_prefix("/a/")`) so `POST /a/e` is not redirected.

Point the client script snippet in `_app.rs` at your proxy paths (for Plausible's per-site `pa-*.js` script, pass `{ endpoint: "/a/e" }` to `plausible.init()`):

```rust,fragment
const PLAUSIBLE_INIT: &str = r#"window.plausible=window.plausible||function(){(plausible.q=plausible.q||[]).push(arguments)},plausible.init=plausible.init||function(i){plausible.o=i||{}};plausible.init({endpoint:'/a/e'});"#;

let _head = rsx! {
    Head {
        script { r#async: true, src: "/a/s.js" }
        script { dangerous_inner_html: PLAUSIBLE_INIT }
    }
};
```

## Automatic Tracking & Deduplication

After `ctx.next().await`, `PlausibleMiddleware` automatically emits:

- **`pageview`** on `GET` + `2xx` + `Content-Type: text/html`
- **`404`** on `404` responses (with `props.path` set to the requested path)
- **`File Download`** on `GET` + `2xx` responses with `Content-Disposition: attachment` or a file extension in Plausible's default download list

When `mount_proxy` is enabled, an in-memory `InMemoryDedupCache` (10s TTL, 10,000 entries, salted 64-bit `xxhash32x2` fingerprint) is enabled automatically so a client-side pageview posted to `/a/e` right after the server-rendered HTML load returns `202` without double-counting upstream. Custom events always pass through.

Skip automatic tracking on health checks or admin routes with `.exclude(...)`:

```rust,fragment
use frosh_plausible::{AppPlausibleExt, PlausibleConfig};

let app = App::<AppState>::new().with_plausible(
    PlausibleConfig::new("example.com")
        .mount_proxy(false)
        .exclude(|req| req.uri().path().starts_with("/_health")),
);
```

## Explicit Custom Events

`PlausibleMiddleware` attaches `PlausibleTracker` to request extensions. Call `ctx.plausible()` from any route handler (even on excluded paths):

```rust
// src/routes/signup.rs
use frosh::poem::http::StatusCode;
use frosh::prelude::*;
use frosh_plausible::{EventOverrides, PlausibleContextExt};

use crate::state::AppState;

pub async fn post(ctx: Context<AppState>) -> RouteResult {
    if let Some(plausible) = ctx.plausible() {
        plausible
            .event(
                ctx.track_request(),
                "Signup",
                EventOverrides::default()
                    .prop("source", "landing")
                    .revenue("EUR", "9.99"),
            )
            .await;
    }
    Ok(ctx.redirect("/thanks", StatusCode::SEE_OTHER))
}
```

## IP Header Presets, Retries & Health Check

- **IP headers:** Default precedence is `X-Real-IP`, then `X-Forwarded-For`, falling back to Frosh's `ctx.info().remote_addr`. Pick a platform preset when deployed behind a specific edge: `IpHeaders::CLOUDFLARE`, `IpHeaders::FLY`, `IpHeaders::AKAMAI`, or `IpHeaders::VERCEL`.
- **Retries:** Event retries are off by default (`RetryOptions::default()` uses 1 attempt). Enabling retries only repeats pre-flight network failures (DNS/connect/TLS), never timeouts or received HTTP responses, so events are not double-counted. Static script fetches retry both transport errors and 5xx responses (3 attempts by default).
- **Health check:** Poll Plausible's `/api/health` endpoint with `check_health(&ReqwestTransport::new(), CheckHealthOptions::default()).await`.
