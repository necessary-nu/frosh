# WebSockets & OpenTelemetry

## WebSockets (`ctx.upgrade`)

Upgrade any route to a WebSocket connection using `ctx.upgrade(...)` and `futures_util::{SinkExt, StreamExt}`:

```rust
use frosh::prelude::*;
use futures_util::{SinkExt, StreamExt};

let app = App::<AppState>::new().get("/ws", |ctx| async move {
    ctx.upgrade(|mut socket| async move {
        while let Some(Ok(msg)) = socket.next().await {
            match msg {
                WsMessage::Text(text) => {
                    let _ = socket.send(WsMessage::Text(format!("echo: {text}"))).await;
                }
                WsMessage::Close(_) => break,
                _ => {}
            }
        }
    })
    .await
});
```

`ctx.upgrade` rejects a handshake whose `Origin` is not the request's own host with `403`. To accept other origins, add them with `CsrfConfig::allow_origin` and register the [`csrf` middleware](security.md#csrf-protection-csrf). Upgrading through `poem`'s own `WebSocket` extractor skips this check.

### Subprotocols (`ctx.upgrade_with_protocols`)

When a client offers subprotocols (`new WebSocket(url, ["chat.v2", "chat.v1"])`), browsers close the connection unless the server picks one. Pass the ones your handler supports:

```rust
let app = App::<AppState>::new().get("/chat", |ctx| async move {
    ctx.upgrade_with_protocols(["chat.v1", "chat.v2"], |socket| async move {
        serve_chat(socket).await;
    })
    .await
});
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
let app = App::<AppState>::new().get("/upload", |ctx| async move {
    ctx.with_ws_limits(WsLimits {
        max_message_size: 16 * 1024 * 1024,
        ..WsLimits::default()
    })
    .upgrade(|socket| async move {
        receive_upload(socket).await;
    })
    .await
});
```

To change them for every socket in an app, do it in a middleware:

```rust
let app = App::<AppState>::new()
    .use_middleware(|ctx| ctx.with_ws_limits(WsLimits { max_message_size: 64 * 1024, ..WsLimits::default() }).next());
```

`socket.send(...).await` waits while the client is slow. If other tasks queue messages for the socket, use a bounded channel, because these limits do not cover your own queues.

## OpenTelemetry (`opentelemetry` / `opentelemetry_with`)

Frosh includes OpenTelemetry-compatible HTTP tracing middleware with W3C `traceparent` propagation, configurable sampling, and span recording. It does not export spans: to send them to a collector, pass them to an exporter from a [span sink](#programmatic-configuration--span-sink).

### Zero-Config (Environment Variables)

```rust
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

```rust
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
