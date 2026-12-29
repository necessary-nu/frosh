# Server-Side Plausible Analytics

## Standalone Workspace Crate

> [spec:frosh:def:plausible.crate]
> `frosh-plausible` is a standalone server-side workspace crate providing
> Plausible Analytics event emission, first-party script and event proxying,
> double-count deduplication, outbound-link redirect tracking, upstream
> health checks, and a Frosh `App<S>` adapter. It MUST depend on
> `frosh-server` without adding any dependency or feature flag to the
> `frosh` umbrella crate, and MUST abstract outbound HTTP delivery behind
> an injectable transport trait with a default `reqwest` implementation.

## Event Delivery, Retries & Header Extraction

> [spec:frosh:req:plausible.event-and-headers]
> `send_event` MUST `POST` JSON `EventPayload` payloads (`name`, `url`,
> `domain`, and optional `referrer`, `props`, `revenue`, `interactive`) to
> the configured endpoint (default `https://plausible.io/api/event`) with
> `Content-Type: application/json`, `User-Agent`, optional
> `X-Forwarded-For`, and optional `X-Debug-Request: true`.
>
> Event delivery retry (`RetryOptions`, default 1 attempt) MUST retry only
> pre-flight network failures (DNS, connect, TLS) with exponential backoff
> and MUST NOT retry on timeouts or any received HTTP response (including
> 5xx). Static asset retry for upstream script fetches MUST retry both
> transport errors and 5xx responses up to the configured attempt count.
>
> Header helpers MUST extract client IPs using configurable header priority
> lists (default `X-Real-IP`, `X-Forwarded-For`, plus presets for
> Cloudflare, Fly, Akamai, and Vercel) selecting the first valid IPv4/IPv6
> entry (stripping IPv6 brackets) and falling back to a validated socket
> address. URL extraction MUST honor `X-Forwarded-Proto`,
> `X-Forwarded-Host`, and `Host` (taking the first comma-separated value);
> referrer extraction MUST drop same-host referrers.

## Pageview Deduplication

> [spec:frosh:req:plausible.dedup]
> `InMemoryDedupCache` (implementing `DedupCache`) MUST record salted
> 64-bit `xxhash32x2_hex` fingerprints (two independent `xxhash32` passes
> seeded from a per-process random seed) computed over
> `User-Agent|Client-IP|Accept-Language|canonical-path|event-name`.
> `canonicalize_path` MUST strip scheme, host, query, fragment, and
> trailing slashes (preserving `"/"`). `claim` MUST return `true` at most
> once within the configured TTL (default 10s), consuming the entry, and
> `register` MUST refresh insertion order and evict the oldest entries once
> `max_entries` (default 10,000) is exceeded.

## Tracker & Response Detection

> [spec:frosh:req:plausible.tracker-and-detect]
> `PlausibleTracker` MUST provide `pageview`, `event`, `not_found` (event
> `"404"` with `props.path`), and `download` (event `"File Download"` with
> `props.url`), merging per-request `default_props` with per-call overrides,
> skipping emission when no `User-Agent` is present, registering a dedup
> fingerprint for `"pageview"` events when a dedup cache and client IP are
> present, supporting fire-and-forget vs awaited delivery, and routing
> delivery errors to `on_error`.
>
> `should_pageview` MUST match `GET` requests with 2xx `text/html`
> responses. `is_download` MUST match `GET` requests with 2xx responses
> carrying `Content-Disposition: attachment` or a URL pathname whose
> extension is in the configured download extension set (defaulting to
> Plausible's standard extension list).

## First-Party Proxy, Outbound Redirects & Health Check

> [spec:frosh:req:plausible.proxy-and-outbound]
> `PlausibleProxy::script` MUST accept only `GET` and `HEAD` (405
> otherwise), fetch and cache the upstream script in memory for the
> configured TTL (default 86,400s) with single-flight refresh coalescing
> and permissive asset retries, honor `If-None-Match` and
> `If-Modified-Since` with `304 Not Modified`, and omit the body for
> `HEAD`.
>
> `PlausibleProxy::event` MUST accept only `POST` (405 otherwise), suppress
> client-side `"pageview"` events whose fingerprint matches the shared
> `DedupCache` with `202 Accepted` without forwarding upstream, and
> otherwise forward the body with resolved `X-Forwarded-For`, `User-Agent`,
> `Content-Type`, and optional `X-Debug-Request`, stripping unrelated
> request headers such as `Cookie` and `Authorization` and passing through
> upstream status, body, `Content-Type`, and `Cache-Control`.
>
> `OutboundHandler` MUST accept only `GET` and `HEAD` (405 otherwise),
> read and validate the destination query parameter (default `"url"`,
> default validator requiring `http`/`https` and rejecting same-host URLs,
> 400 on invalid/missing/rejected), await an outbound event attributed to
> the `Referer` URL with `props.url` set to the destination when both
> `User-Agent` and `Referer` are present, and respond with `302 Found` to
> the destination even when attribution headers are absent or event send
> fails.
>
> `check_health` MUST `GET` the configured health endpoint (default
> `https://plausible.io/api/health`) within the configured timeout, parse
> JSON subsystem statuses when present, and return `ok = true` only when
> the HTTP status is 2xx and every reported subsystem equals `"ok"`.

> [spec:frosh:req:plausible.script-field-names]
> `PlausibleProxy::event` MUST recognise a `"pageview"` by the field names
> that each of Plausible's scripts sends: `n` and `u` in `pa-*.js`, `name`
> and `url` in the older script. The body it forwards MUST stay as the
> browser sent it.

## Frosh Adapter & Documentation

> [spec:frosh:req:plausible.frosh-adapter]
> `install_plausible` (and `AppPlausibleExt::with_plausible`) MUST validate
> that `upstream_script_url`, `script_path`, and `event_path` are present
> whenever `mount_proxy` is enabled, mount `GET`/`HEAD` on `script_path`,
> `POST` on `event_path`, and optional `GET`/`HEAD` on `outbound_path`,
> auto-enable shared server/client pageview dedup when `mount_proxy` is
> enabled unless disabled, and install `PlausibleMiddleware`.
>
> `PlausibleMiddleware` MUST attach `PlausibleTracker` to request
> extensions (accessible via `Context::plausible()` through
> `PlausibleContextExt`), fall back to `ctx.info().remote_addr` for client
> IP resolution, honor `exclude` predicates for automatic tracking without
> blocking explicit `tracker.event(...)` calls, and automatically emit
> `404`, `File Download`, or `pageview` events after `ctx.next().await`.
> Documentation MUST describe installing and configuring `frosh-plausible`
> in `docs/advanced/plausible.md`.
