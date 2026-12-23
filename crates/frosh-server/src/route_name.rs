use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use poem::{PathPattern, Request};
use tracing::Span;

/// The pattern of the route a request reaches. The dispatch leaves it here for
/// the spans around it, which only ever see the raw path, and which an error
/// page answers with a response of its own.
#[derive(Clone, Default)]
pub(crate) struct RouteName(Arc<Mutex<NamedSpans>>);

#[derive(Default)]
struct NamedSpans {
    pattern: Option<String>,
    spans: Vec<(Span, &'static str)>,
}

impl RouteName {
    /// To be called by whatever calls the handlers of a route. `file_pattern`
    /// is that of a file route, and empty for a registered one: poem keeps
    /// the pattern of those in the request, together with every prefix that
    /// their app is mounted at.
    // [spec:frosh:req:runtime-net.opentelemetry+2]
    pub(crate) fn record(req: &Request, file_pattern: &str) {
        let Some(name) = req.extensions().get::<Self>() else {
            return;
        };
        let prefix = req.data::<PathPattern>().map_or("", |pattern| &pattern.0);
        let pattern = format!("{}{file_pattern}", prefix.trim_end_matches('/'));
        let pattern = match pattern.trim_end_matches('/') {
            "" => "/",
            pattern => pattern,
        };
        let mut named = name.lock();
        for (span, method) in &named.spans {
            span.record("http.route", pattern);
            span.record("otel.name", format!("{method} {pattern}"));
        }
        named.pattern = Some(pattern.to_owned());
    }

    pub(crate) fn name_when_known(&self, span: Span, method: &'static str) {
        self.lock().spans.push((span, method));
    }

    pub(crate) fn pattern(&self) -> Option<String> {
        self.lock().pattern.clone()
    }

    fn lock(&self) -> MutexGuard<'_, NamedSpans> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::{Debug, Write};
    use std::sync::{Arc, Mutex};

    use poem::http::{Method, StatusCode};
    use tracing::field::{Field, Visit};
    use tracing::span::{Attributes, Id, Record};
    use tracing::{Event, Metadata, Subscriber};

    use crate::{App, FsRoute, FsRouter, OtelConfig, OtelMiddleware, opentelemetry_with};

    /// Writes down every field of every span.
    #[derive(Clone, Default)]
    struct SpanLog(Arc<Mutex<String>>);

    impl Visit for SpanLog {
        fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
            writeln!(self.0.lock().unwrap(), "{field}={value:?}").unwrap();
        }
    }

    impl Subscriber for SpanLog {
        fn enabled(&self, _: &Metadata<'_>) -> bool {
            true
        }

        fn new_span(&self, attributes: &Attributes<'_>) -> Id {
            attributes.record(&mut self.clone());
            Id::from_u64(1)
        }

        fn record(&self, _: &Id, values: &Record<'_>) {
            values.record(&mut self.clone());
        }

        fn record_follows_from(&self, _: &Id, _: &Id) {}

        fn event(&self, _: &Event<'_>) {}

        fn enter(&self, _: &Id) {}

        fn exit(&self, _: &Id) {}
    }

    fn file_page(pattern: &str) -> FsRoute<()> {
        FsRoute::new(pattern).get(|_ctx| async { "page" })
    }

    fn app() -> App<()> {
        let admin = App::<()>::new()
            .get("/", |_ctx| async { "home" })
            .get("/users/:id", |_ctx| async { "user" })
            .fs_routes(FsRouter::default().route(file_page("/files/*path")));
        App::<()>::new()
            .get("/", |_ctx| async { "home" })
            .get("/orders/:id", |_ctx| async { "order" })
            .get("/broken/:id", |_ctx| async {
                Err::<String, _>(poem::Error::from_status(StatusCode::BAD_GATEWAY))
            })
            .mount_app("/admin", admin)
            .fs_routes(
                FsRouter::default()
                    .route(file_page("/blog/:slug"))
                    .route(file_page("/admin/reports/:id"))
                    .boundary(FsRoute::new("/")),
            )
            .on_error(|_ctx, err| async move { err.into_response() })
    }

    /// Lists the spans that requests to an app end up in, then every field the
    /// spans were given.
    async fn trace(
        app: fn(OtelMiddleware) -> App<()>,
        requests: &[(&str, &str)],
    ) -> (Vec<String>, String) {
        let spans = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&spans);
        let otel = opentelemetry_with(OtelConfig::default()).with_sink(move |span| {
            let line = format!("{} {} {}", span.method, span.route, span.status_code);
            sink.lock().unwrap().push(line);
        });
        let client = app(otel).test_client();
        let log = SpanLog::default();
        let logging = tracing::subscriber::set_default(log.clone());
        for (method, path) in requests {
            let method = Method::from_bytes(method.as_bytes()).unwrap();
            client.request(method, *path).send().await;
        }
        drop(logging);
        let spans = std::mem::take(&mut *spans.lock().unwrap());
        let fields = log.0.lock().unwrap().clone();
        (spans, fields)
    }

    // [spec:frosh:req:runtime-net.opentelemetry+2/test]
    #[tokio::test]
    async fn spans_name_the_route_not_the_path() -> Result<(), String> {
        struct Report {
            spans: Vec<String>,
            fields: String,
            under_a_base_path: Vec<String>,
            traced_twice: Vec<String>,
        }

        async fn produce() -> Report {
            let requests = [
                ("GET", "/"),
                ("GET", "/orders/s3cret"),
                ("POST", "/orders/s3cret"),
                ("BREW", "/orders/s3cret"),
                ("GET", "/broken/s3cret"),
                ("GET", "/blog/s3cret"),
                ("GET", "/admin"),
                ("GET", "/admin/users/s3cret"),
                ("GET", "/admin/files/s3cret/a.txt"),
                ("GET", "/admin/reports/s3cret"),
                ("GET", "/s3cret"),
            ];
            let (spans, fields) = trace(|otel| app().with(otel), &requests).await;
            let (under_a_base_path, _) = trace(
                |otel| app().base_path("/v1").with(otel),
                &[
                    ("GET", "/v1/orders/1"),
                    ("GET", "/v1/blog/1"),
                    ("GET", "/v1/admin/reports/1"),
                ],
            )
            .await;
            let (traced_twice, _) = trace(
                |otel| {
                    let shop = app().with(otel.clone());
                    App::<()>::new().with(otel).mount_app("/shop", shop)
                },
                &[("GET", "/shop/admin/reports/1")],
            )
            .await;
            Report {
                spans,
                fields,
                under_a_base_path,
                traced_twice,
            }
        }

        fn assert_report(
            Report {
                spans,
                fields,
                under_a_base_path,
                traced_twice,
            }: Report,
        ) -> Result<(), String> {
            let expected = [
                "GET / 200",
                "GET /orders/:id 200",
                "POST /orders/:id 405",
                "_OTHER /orders/:id 405",
                "GET /broken/:id 502",
                "GET /blog/:slug 200",
                "GET /admin 200",
                "GET /admin/users/:id 200",
                "GET /admin/files/*path 200",
                "GET /admin/reports/:id 200",
                "GET unmatched 404",
            ];
            if spans != expected {
                return Err(format!("wrong routes: {spans:#?}"));
            }
            let expected = [
                "GET /v1/orders/:id 200",
                "GET /v1/blog/:slug 200",
                "GET /v1/admin/reports/:id 200",
            ];
            if under_a_base_path != expected {
                return Err(format!("wrong below a base path: {under_a_base_path:?}"));
            }
            if traced_twice != ["GET /shop/admin/reports/:id 200"; 2] {
                return Err(format!("wrong when traced twice: {traced_twice:?}"));
            }
            if fields.contains("s3cret") || fields.contains("BREW") {
                return Err(format!("a span holds what the client sent: {fields}"));
            }
            for field in [
                "http.route=\"/orders/:id\"",
                "otel.name=\"GET /orders/:id\"",
                "otel.name=\"HTTP /orders/:id\"",
            ] {
                if !fields.lines().any(|line| line == field) {
                    return Err(format!("no span has {field}: {fields}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}
