# WebSockets & OpenTelemetry Runtime

## WebSockets

> [spec:frosh:req:runtime-net.websocket-upgrade]
> `Context::upgrade` MUST upgrade valid WebSocket handshake requests via
> Poem's WebSocket support, exposing async message send and receive
> streams to route handlers and returning an HTTP 4xx error when upgrade
> headers are missing or invalid.

## OpenTelemetry

> [spec:frosh:req:runtime-net.opentelemetry]
> Frosh's built-in OpenTelemetry middleware MUST wrap incoming Poem
> requests and middleware execution in tracing spans recording HTTP
> method, route, and status code, propagate W3C trace context headers,
> and respect standard `OTEL_*` environment configuration.
