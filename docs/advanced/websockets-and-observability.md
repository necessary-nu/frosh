# WebSockets & OpenTelemetry

## WebSockets (`ctx.upgrade`)

Any `get` handler can upgrade its request to a WebSocket with `ctx.upgrade(...)`. Reading and writing needs the traits of `futures-util`:

```toml
[target.'cfg(not(target_arch = "wasm32"))'.dependencies]
futures-util = "0.3"
```

```rust
// src/routes/echo.rs
use frosh::prelude::*;
use futures_util::{SinkExt, StreamExt};

use crate::state::AppState;

pub async fn get(ctx: Context<AppState>) -> RouteResult {
    ctx.upgrade(|mut socket| async move {
        while let Some(Ok(message)) = socket.next().await {
            let WsMessage::Text(text) = message else {
                continue;
            };
            let reply = WsMessage::Text(format!("echo: {text}"));
            if socket.send(reply).await.is_err() {
                return;
            }
        }
    })
    .await
}
```

`ctx.upgrade` rejects a handshake whose `Origin` is not the request's own host with `403`. To accept other origins, add them with `CsrfConfig::allow_origin` and register the [`csrf` middleware](security.md#csrf-protection-csrf). Upgrading through `poem`'s own `WebSocket` extractor skips this check.

### Subprotocols (`ctx.upgrade_with_protocols`)

When a client offers subprotocols (`new WebSocket(url, ["chat.v2", "chat.v1"])`), browsers close the connection unless the server picks one. Pass the ones your handler supports:

```rust
// src/routes/chat.rs
use frosh::prelude::*;
use futures_util::StreamExt;

use crate::state::AppState;

async fn serve_chat(mut socket: WebSocketStream) {
    while let Some(Ok(message)) = socket.next().await {
        if let WsMessage::Text(text) = message {
            tracing::info!("someone says {text}");
        }
    }
}

pub async fn get(ctx: Context<AppState>) -> RouteResult {
    ctx.upgrade_with_protocols(["chat.v1", "chat.v2"], serve_chat)
        .await
}
```

Frosh answers with the first subprotocol the client lists that your handler supports. If none match, the socket still opens on the server, without a `Sec-WebSocket-Protocol` header.

### Limits (`ctx.with_ws_limits`)

Each socket has two memory limits:

| `WsLimits` field | Default | When it is exceeded |
| --- | --- | --- |
| `max_message_size` | 1 MiB | A larger message from the client makes `socket.next()` return an error, and the connection closes when your handler returns. |
| `max_write_buffer_size` | 4 MiB | `socket.send(...)` returns an error once this much data is waiting for a slow client. A single message you send must fit too. |

The defaults leave room for chat and GraphQL traffic. Change them before you upgrade, with either method:

```rust
// src/routes/upload.rs
use frosh::prelude::*;
use futures_util::StreamExt;

use crate::state::AppState;

pub async fn get(ctx: Context<AppState>) -> RouteResult {
    let limits = WsLimits {
        max_message_size: 16 * 1024 * 1024,
        ..WsLimits::default()
    };
    ctx.with_ws_limits(limits)
        .upgrade(|mut socket| async move {
            while let Some(Ok(message)) = socket.next().await {
                tracing::info!("received {} bytes", message.as_bytes().len());
            }
        })
        .await
}
```

To change them for every socket in an app, do it in a middleware:

```rust,fragment
let limits = WsLimits {
    max_message_size: 64 * 1024,
    ..WsLimits::default()
};
let app = App::<AppState>::new().use_middleware(move |ctx| ctx.with_ws_limits(limits).next());
```

`socket.send(...).await` waits while the client is slow. If other tasks queue messages for the socket, use a bounded channel, because these limits do not cover your own queues.

## OpenTelemetry (`opentelemetry` / `opentelemetry_with`)

Frosh includes OpenTelemetry-compatible HTTP tracing middleware with W3C `traceparent` propagation, configurable sampling, and span recording. It does not export spans: to send them to a collector, pass them to an exporter from a [span sink](#programmatic-configuration--span-sink).

### Zero-Config (Environment Variables)

```rust,fragment
let app = App::<AppState>::new().with(opentelemetry());
```

`OtelConfig::from_env()` reads these standard OpenTelemetry environment variables:

- `OTEL_SDK_DISABLED=true`
- `OTEL_SERVICE_NAME`
- `OTEL_TRACES_SAMPLER` (`always_on`, `always_off`, `traceidratio`, `parentbased_always_on`, `parentbased_always_off`, `parentbased_traceidratio`)
- `OTEL_TRACES_SAMPLER_ARG` (the share of traces the `traceidratio` samplers keep, `0.0..=1.0`)
- `OTEL_RESOURCE_ATTRIBUTES` (`key=value,key2=value2`); `service.name` applies when `OTEL_SERVICE_NAME` is not set

The `parentbased_` samplers follow the caller's decision when a request carries a `traceparent`, and decide by themselves otherwise. Since Frosh has no exporter, `OTEL_EXPORTER_OTLP_ENDPOINT` and the other `OTEL_EXPORTER_*` variables have no effect on it.

### Programmatic Configuration & Span Sink

```rust,fragment
let otel = opentelemetry_with(OtelConfig {
    service_name: "my-frosh-service".to_owned(),
    sampler: TraceSampler::ParentBasedAlwaysOn,
    ..OtelConfig::default()
})
.with_sink(|record: SpanRecord| {
    if record.sampled {
        tracing::info!(
            trace_id = %record.trace_id,
            span_id = %record.span_id,
            status = record.status_code,
            duration_us = %record.duration_micros,
            "http span"
        );
    }
});

let app = App::<AppState>::new().with(otel);
```

The sink receives a `SpanRecord` as each request finishes, sampled or not: check `record.sampled` before you export one. It also carries the service name and the resource attributes.

`record.route`, like `http.route` on the `tracing` span, is the pattern of the matched route (`/blog/:slug`, with the prefix of a mounted app), never the requested path. Random URLs therefore cannot create endless series, and tokens in URLs stay out of your telemetry. A request that reaches no route, such as a 404 or a static file, is recorded as `unmatched`, and a method that OpenTelemetry does not know as `_OTHER`.

Inside any downstream handler or middleware, read the active trace context with `ctx.trace_context()`.
