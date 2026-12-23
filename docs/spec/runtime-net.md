# WebSockets & OpenTelemetry Runtime

## WebSockets

> [spec:frosh:req:runtime-net.websocket-upgrade]
> `Context::upgrade` MUST upgrade valid WebSocket handshake requests via
> Poem's WebSocket support, exposing async message send and receive
> streams to route handlers and returning an HTTP 4xx error when upgrade
> headers are missing or invalid.

> [spec:frosh:req:runtime-net.websocket-subprotocols]
> `Context::upgrade_with_protocols` MUST answer a WebSocket handshake
> with the first subprotocol the client offers that the handler supports,
> echoed in `Sec-WebSocket-Protocol`, and MUST omit that header when none
> match. It MUST apply the same `Origin` check as `Context::upgrade`.

> [spec:frosh:req:runtime-net.websocket-limits]
> A socket upgraded through `Context` MUST fail when the client sends a
> message larger than 1 MiB, and MUST NOT hold more than 4 MiB of data the
> client has yet to read. `Context::with_ws_limits` MUST replace both limits
> for `Context::upgrade` and `Context::upgrade_with_protocols` alike, whether
> the handler or a middleware calls it.

> [spec:frosh:req:runtime-net.upgrade-routing]
> A request carrying an `Upgrade` header MUST reach the file route
> matching its path with its connection upgrade intact, whether or not
> the `App` also registers routes or mounts sub-apps, unless a registered
> route or a route of a mounted sub-app matches the same path.

## OpenTelemetry

> [spec:frosh:req:runtime-net.opentelemetry+2]
> Frosh's built-in OpenTelemetry middleware MUST wrap incoming Poem
> requests and middleware execution in tracing spans recording HTTP
> method, route, and status code. The route MUST be the pattern of the
> matched route with every prefix it is mounted under, and a constant when
> none matches; neither the path nor a method unknown to OpenTelemetry may
> reach a span. It MUST propagate W3C trace context headers, passing on
> only valid `tracestate` members, MUST NOT trace a request under an id
> that is not random, and MUST respect the standard variables that name
> the service (`OTEL_SERVICE_NAME`, `OTEL_RESOURCE_ATTRIBUTES`), choose
> what is sampled (`OTEL_TRACES_SAMPLER`, `OTEL_TRACES_SAMPLER_ARG`) and
> turn it off (`OTEL_SDK_DISABLED`). It MUST hand every finished span to
> the application's sink, which may export it; it exports none itself.
