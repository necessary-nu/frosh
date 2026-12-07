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

## OpenTelemetry (`opentelemetry` / `opentelemetry_with`)

Frosh includes OpenTelemetry-compatible HTTP tracing middleware with W3C `traceparent` propagation, configurable sampling, and span recording.

### Zero-Config (Environment Variables)

```rust
let app = App::<AppState>::new().with(opentelemetry());
```

`OtelConfig::from_env()` honors standard OpenTelemetry environment variables:

- `OTEL_SDK_DISABLED=true`
- `OTEL_SERVICE_NAME`
- `OTEL_EXPORTER_OTLP_ENDPOINT`
- `OTEL_TRACES_SAMPLER` (`always_on`, `always_off`, `parentbased_always_on`, `parentbased_always_off`, `traceidratio`)
- `OTEL_TRACES_SAMPLER_ARG` (sampling ratio `0.0..=1.0`)
- `OTEL_RESOURCE_ATTRIBUTES` (`key=value,key2=value2`)

### Programmatic Configuration & Span Sink

```rust
let otel = opentelemetry_with(OtelConfig {
    service_name: "my-frosh-service".to_owned(),
    sampler: TraceSampler::ParentBasedAlwaysOn,
    ..OtelConfig::default()
})
.with_sink(|record: SpanRecord| {
    tracing::info!(
        trace_id = %record.trace_id,
        span_id = %record.span_id,
        status = record.status_code,
        duration_ms = record.duration_ms,
        "http span"
    );
});

let app = App::<AppState>::new().with(otel);
```

Inside any downstream handler or middleware, read the active trace context with `ctx.trace_context()`.
