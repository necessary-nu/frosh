use std::error::Error as StdError;
use std::fmt;
use std::sync::Arc;

use poem::error::ResponseError;
use poem::http::{StatusCode, header};
use poem::{Request, Response};

use crate::app::{RenderExtensionsSnap, RequestHeadSnap};
use crate::chain::ErrorStateSlot;
use crate::context::{Context, ErrorHandler, Handler, RouteResult};
use crate::info::ConnectionInfo;
use crate::layout::{LayoutChain, RsxLayoutChain};
use crate::panics::{self, Asked};
use crate::security::ErrorHeaders;

// [spec:frosh:def:ssr.http-errors]
pub struct HttpError {
    pub status: StatusCode,
    pub message: String,
    source: Option<Box<dyn StdError + Send + Sync>>,
}

impl HttpError {
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            source: None,
        }
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, message)
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, message)
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, message)
    }

    pub fn with_source(
        status: StatusCode,
        message: impl Into<String>,
        source: impl StdError + Send + Sync + 'static,
    ) -> Self {
        Self {
            status,
            message: message.into(),
            source: Some(Box::new(source)),
        }
    }
}

impl fmt::Debug for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpError")
            .field("status", &self.status)
            .field("message", &self.message)
            .finish()
    }
}

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl StdError for HttpError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.source
            .as_deref()
            .map(|e| e as &(dyn StdError + 'static))
    }
}

impl ResponseError for HttpError {
    fn status(&self) -> StatusCode {
        self.status
    }

    fn as_response(&self) -> Response {
        Response::builder()
            .status(self.status)
            .body(self.message.clone())
    }
}

pub struct NotFoundError {
    pub message: String,
    source: Option<Box<dyn StdError + Send + Sync>>,
}

impl Default for NotFoundError {
    fn default() -> Self {
        Self::new("Not Found")
    }
}

impl NotFoundError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            source: None,
        }
    }

    pub fn with_source(
        message: impl Into<String>,
        source: impl StdError + Send + Sync + 'static,
    ) -> Self {
        Self {
            message: message.into(),
            source: Some(Box::new(source)),
        }
    }
}

impl fmt::Debug for NotFoundError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NotFoundError")
            .field("message", &self.message)
            .finish()
    }
}

impl fmt::Display for NotFoundError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl StdError for NotFoundError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.source
            .as_deref()
            .map(|e| e as &(dyn StdError + 'static))
    }
}

impl ResponseError for NotFoundError {
    fn status(&self) -> StatusCode {
        StatusCode::NOT_FOUND
    }

    fn as_response(&self) -> Response {
        Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(self.message.clone())
    }
}

pub struct MethodNotAllowedError {
    pub allowed: Vec<String>,
    pub message: String,
    source: Option<Box<dyn StdError + Send + Sync>>,
}

impl MethodNotAllowedError {
    pub fn new(allowed: Vec<String>) -> Self {
        Self {
            allowed,
            message: "Method Not Allowed".to_owned(),
            source: None,
        }
    }

    pub fn with_source(
        allowed: Vec<String>,
        message: impl Into<String>,
        source: impl StdError + Send + Sync + 'static,
    ) -> Self {
        Self {
            allowed,
            message: message.into(),
            source: Some(Box::new(source)),
        }
    }
}

impl fmt::Debug for MethodNotAllowedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MethodNotAllowedError")
            .field("allowed", &self.allowed)
            .field("message", &self.message)
            .finish()
    }
}

impl fmt::Display for MethodNotAllowedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl StdError for MethodNotAllowedError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.source
            .as_deref()
            .map(|e| e as &(dyn StdError + 'static))
    }
}

impl ResponseError for MethodNotAllowedError {
    fn status(&self) -> StatusCode {
        StatusCode::METHOD_NOT_ALLOWED
    }

    fn as_response(&self) -> Response {
        Response::builder()
            .status(StatusCode::METHOD_NOT_ALLOWED)
            .header(header::ALLOW, self.allowed.join(", "))
            .body(self.message.clone())
    }
}

/// What is left to describe a request once a handler has consumed it.
pub(crate) struct FailedRequest<S> {
    head: RequestHeadSnap,
    extensions: RenderExtensionsSnap,
    state: ErrorStateSlot<S>,
    info: ConnectionInfo,
    layouts: LayoutChain,
    rsx_layouts: RsxLayoutChain<S>,
}

impl<S: Clone + Send + Sync + 'static> FailedRequest<S> {
    pub(crate) fn capture(
        req: &mut Request,
        state: &S,
        info: &ConnectionInfo,
        layouts: &LayoutChain,
        rsx_layouts: &RsxLayoutChain<S>,
    ) -> Self {
        Self {
            state: ErrorStateSlot::open(req, state),
            head: RequestHeadSnap::capture(req),
            extensions: RenderExtensionsSnap::capture(req),
            info: info.clone(),
            layouts: layouts.clone(),
            rsx_layouts: rsx_layouts.clone(),
        }
    }

    /// Runs an error handler on a context like that of the request.
    // [spec:frosh:req:app.panics]
    async fn answer_with<Fut>(&self, handler: impl FnOnce(Context<S>) -> Fut) -> RouteResult
    where
        Fut: Future<Output = RouteResult>,
    {
        let mut req = self.head.clone().into_request();
        self.extensions.clone().apply_to(&mut req);
        panics::answer(Asked::by(&req), async {
            let ctx = Context::new_with_rsx(
                req,
                self.state.latest(),
                self.info.clone(),
                self.layouts.clone(),
                self.rsx_layouts.clone(),
            );
            handler(ctx).await
        })
        .await
    }
}

/// Marks an error that came out of an app's or route's own error pages. The
/// middleware it then passes would otherwise ask the same pages again.
#[derive(Clone, Copy, PartialEq, Eq)]
struct RaisedByPages(usize);

/// The handlers that answer the failed requests of an app or a route.
pub(crate) struct ErrorPages<S> {
    not_found: Option<Arc<dyn Handler<S>>>,
    on_error: Option<Arc<dyn ErrorHandler<S>>>,
}

impl<S: Clone + Send + Sync + 'static> ErrorPages<S> {
    pub(crate) fn new(
        not_found: Option<Arc<dyn Handler<S>>>,
        on_error: Option<Arc<dyn ErrorHandler<S>>>,
    ) -> Option<Arc<Self>> {
        (not_found.is_some() || on_error.is_some()).then(|| {
            Arc::new(Self {
                not_found,
                on_error,
            })
        })
    }

    // [spec:frosh:req:app.error-and-not-found+1]
    // [spec:frosh:req:security.cors+1]
    pub(crate) async fn answer(
        self: Arc<Self>,
        failed: FailedRequest<S>,
        err: poem::Error,
    ) -> RouteResult {
        let mark = RaisedByPages(Arc::as_ptr(&self).addr());
        if err.data() == Some(&mark) {
            return Err(err);
        }
        let cors_headers = err.data::<ErrorHeaders>().cloned();
        match self.page(failed, err).await {
            Ok(mut page) => {
                if let Some(headers) = cors_headers {
                    headers.add_to(&mut page);
                }
                Ok(page)
            }
            Err(mut raised) => {
                raised.set_data(mark);
                if let Some(headers) = cors_headers {
                    raised.set_data(headers);
                }
                Err(raised)
            }
        }
    }

    async fn page(&self, failed: FailedRequest<S>, mut err: poem::Error) -> RouteResult {
        if let Some(not_found) = &self.not_found
            && err.is::<poem::error::NotFoundError>()
        {
            match failed.answer_with(|ctx| not_found.call(ctx)).await {
                Ok(page) => return Ok(page),
                Err(raised) => err = raised,
            }
        }
        match &self.on_error {
            Some(on_error) => failed.answer_with(|ctx| on_error.call(ctx, err)).await,
            None => Err(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use dioxus::prelude::*;
    use poem::Response;
    use poem::http::{HeaderMap, StatusCode, header};

    use crate::{
        App, Context, CorsConfig, CspConfig, FsRoute, FsRouter, HttpError, MiddlewareGroup,
        SharedMiddleware, cors, csp, middleware_fn,
    };

    fn stamp<S: Clone + Send + Sync + 'static>(name: &'static str) -> SharedMiddleware<S> {
        middleware_fn(move |ctx: Context<S>| async move {
            let mut response = ctx.next().await?;
            response.headers_mut().insert(name, "seen".parse().unwrap());
            Ok::<_, poem::Error>(response)
        })
    }

    fn refuse<S: Clone + Send + Sync + 'static>(path: &'static str) -> SharedMiddleware<S> {
        middleware_fn(move |ctx: Context<S>| async move {
            if ctx.url().path() == path {
                return Err(HttpError::new(StatusCode::UNAUTHORIZED, "refused").into());
            }
            ctx.next().await
        })
    }

    fn page(status: StatusCode, body: String) -> Response {
        Response::builder().status(status).body(body)
    }

    // [spec:frosh:def:ssr.http-errors/test]
    #[tokio::test]
    async fn refusals_answer_with_their_status() -> Result<(), String> {
        struct Report {
            answers: Vec<(u16, String)>,
        }

        async fn produce() -> Report {
            let client = App::<()>::new()
                .get("/account", |_ctx| async {
                    Err::<Response, poem::Error>(HttpError::unauthorized("sign in first").into())
                })
                .get("/admin", |_ctx| async {
                    Err::<Response, poem::Error>(HttpError::forbidden("admins only").into())
                })
                .test_client();
            let mut answers = Vec::new();
            for path in ["/account", "/admin"] {
                let response = client.get(path).send().await.0;
                let status = response.status().as_u16();
                answers.push((status, response.into_body().into_string().await.unwrap()));
            }
            Report { answers }
        }

        fn assert_report(Report { answers }: Report) -> Result<(), String> {
            let expected = [
                (401, "sign in first".to_owned()),
                (403, "admins only".to_owned()),
            ];
            if answers != expected {
                return Err(format!("expected {expected:?}, got {answers:?}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:app.error-and-not-found+1/test]
    #[tokio::test]
    async fn error_pages_pass_back_through_middleware() -> Result<(), String> {
        struct Visit {
            path: &'static str,
            status: u16,
            headers: HeaderMap,
            body: String,
        }

        struct Report {
            visits: Vec<Visit>,
        }

        async fn produce() -> Report {
            let nonce = |ctx: &Context<()>| ctx.csp_nonce().unwrap_or("none").to_owned();
            let files = FsRouter::default()
                .route(
                    FsRoute::new("/guide")
                        .with_middlewares([stamp("x-route"), refuse("/guide")])
                        .with_error_handler(move |ctx, err| async move {
                            page(err.status(), format!("guide {}", nonce(&ctx)))
                        }),
                )
                .route(FsRoute::new("/plain").get(|_ctx| async {
                    Err::<String, poem::Error>(HttpError::internal("plain failed").into())
                }));
            let client = App::<()>::new()
                .with(cors(
                    CorsConfig::default().allow_origin("https://partner.example"),
                ))
                .with(csp(CspConfig::new("script-src 'nonce-{nonce}'")))
                .with(MiddlewareGroup::new([
                    stamp("x-outer"),
                    refuse("/grouped"),
                    stamp("x-inner"),
                ]))
                .not_found(move |ctx| async move {
                    page(StatusCode::NOT_FOUND, format!("missing {}", nonce(&ctx)))
                })
                .on_error(move |ctx, err| async move {
                    page(err.status(), format!("failed {}", nonce(&ctx)))
                })
                .get("/boom", |_ctx| async {
                    Err::<String, poem::Error>(HttpError::internal("boom").into())
                })
                .mount_app("/sub", App::<()>::new().get("/", |_ctx| async { "sub" }))
                .fs_routes(files)
                .test_client();

            let mut visits = Vec::new();
            for path in [
                "/missing",
                "/sub/missing",
                "/boom",
                "/plain",
                "/guide",
                "/grouped",
            ] {
                let response = client
                    .get(path)
                    .header(header::ORIGIN, "https://partner.example")
                    .send()
                    .await
                    .0;
                visits.push(Visit {
                    path,
                    status: response.status().as_u16(),
                    headers: response.headers().clone(),
                    body: response.into_body().into_string().await.unwrap(),
                });
            }
            Report { visits }
        }

        fn assert_report(Report { visits }: Report) -> Result<(), String> {
            for Visit {
                path,
                status,
                headers,
                body,
            } in visits
            {
                let (expected_status, expected_page, stamps): (_, _, &[_]) = match path {
                    "/boom" | "/plain" => (500, "failed", &["x-outer", "x-inner"]),
                    "/guide" => (401, "guide", &["x-outer", "x-inner", "x-route"]),
                    "/grouped" => (401, "failed", &["x-outer"]),
                    _ => (404, "missing", &["x-outer", "x-inner"]),
                };
                let policy = headers
                    .get(header::CONTENT_SECURITY_POLICY)
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or_default();
                let nonce = policy
                    .trim_start_matches("script-src 'nonce-")
                    .trim_end_matches('\'');
                if status != expected_status || body != format!("{expected_page} {nonce}") {
                    return Err(format!("{path}: got {status} {body:?} under {policy:?}"));
                }
                if !headers.contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN) {
                    return Err(format!("{path}: the page lacks its CORS headers"));
                }
                if let Some(missing) = stamps.iter().find(|name| !headers.contains_key(**name)) {
                    return Err(format!("{path}: the page did not pass {missing}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:app.error-and-not-found+1/test]
    #[tokio::test]
    async fn failing_error_pages_defer_to_outer_app() -> Result<(), String> {
        struct Report {
            inner_calls: usize,
            outer_calls: usize,
            page: String,
            default_page: String,
        }

        async fn produce() -> Report {
            let inner_calls = Arc::new(AtomicUsize::new(0));
            let outer_calls = Arc::new(AtomicUsize::new(0));
            let failing_app = |calls: &Arc<AtomicUsize>| {
                let calls = Arc::clone(calls);
                App::<()>::new()
                    .with(MiddlewareGroup::new(stamp("x-one")))
                    .with(MiddlewareGroup::new(stamp("x-two")))
                    .not_found(|_ctx| async {
                        Err::<String, poem::Error>(
                            HttpError::bad_request("not_found failed").into(),
                        )
                    })
                    .on_error(move |ctx, err| {
                        calls.fetch_add(1, Ordering::SeqCst);
                        let message = format!("{err} for {}", ctx.url().path());
                        async move {
                            Err::<String, poem::Error>(
                                HttpError::new(StatusCode::IM_A_TEAPOT, message).into(),
                            )
                        }
                    })
            };
            let outer = {
                let calls = Arc::clone(&outer_calls);
                App::<()>::new()
                    .with(MiddlewareGroup::new(stamp("x-three")))
                    .mount_app("/sub", failing_app(&inner_calls))
                    .on_error(move |ctx, err| {
                        calls.fetch_add(1, Ordering::SeqCst);
                        async move { page(err.status(), format!("{err}, then {}", ctx.url())) }
                    })
            };
            let outer = outer.test_client().get("/sub/nope").send().await;
            let alone = failing_app(&Arc::default())
                .test_client()
                .get("/nope")
                .send()
                .await;
            Report {
                page: outer.0.into_body().into_string().await.unwrap(),
                default_page: alone.0.into_body().into_string().await.unwrap(),
                inner_calls: inner_calls.load(Ordering::SeqCst),
                outer_calls: outer_calls.load(Ordering::SeqCst),
            }
        }

        fn assert_report(
            Report {
                inner_calls,
                outer_calls,
                page,
                default_page,
            }: Report,
        ) -> Result<(), String> {
            if (inner_calls, outer_calls) != (1, 1) {
                return Err(format!(
                    "expected one call each, got {inner_calls} and {outer_calls}"
                ));
            }
            if page != "not_found failed for /nope, then /sub/nope" {
                return Err(format!("the outer app rendered {page:?}"));
            }
            if default_page != "not_found failed for /nope" {
                return Err(format!("the error alone rendered {default_page:?}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:app.error-and-not-found+1/test]
    #[tokio::test]
    async fn error_pages_belong_to_the_failing_app() -> Result<(), String> {
        struct Report {
            route_state: String,
            mount_state: String,
            file_route_behind_mount: String,
        }

        async fn produce() -> Report {
            let note = |text: &'static str| {
                middleware_fn(move |mut ctx: Context<String>| async move {
                    ctx.state_mut().push_str(text);
                    ctx.next().await
                })
            };
            let failing_route = |pattern: &str| {
                FsRoute::<String>::new(pattern).get(|_ctx| async {
                    Err::<String, poem::Error>(HttpError::internal("failed").into())
                })
            };
            let sub_app = App::<String>::new()
                .with(MiddlewareGroup::new(note("sub ")))
                .get("/", |_ctx| async {
                    Err::<String, poem::Error>(HttpError::internal("failed").into())
                });
            let picky = App::<String>::new()
                .with(MiddlewareGroup::new(note("picky ")))
                .on_error(|_ctx, err| async move { page(err.status(), "picky page".to_owned()) });
            let client = App::<String>::new()
                .with(MiddlewareGroup::new(note("app ")))
                .on_error(|ctx, err| async move {
                    page(
                        err.status(),
                        format!("{} {}", ctx.url().path(), ctx.state()),
                    )
                })
                .mount_app("/sub", sub_app)
                .mount_app("/picky", picky)
                .fs_routes(
                    FsRouter::default()
                        .route(failing_route("/file").with_middlewares(note("route ")))
                        .route(failing_route("/picky/file").with_middlewares(note("route "))),
                )
                .test_client();
            let body = async |path: &str| {
                let response = client.get(path).send().await;
                response.0.into_body().into_string().await.unwrap()
            };
            Report {
                route_state: body("/file").await,
                mount_state: body("/sub").await,
                file_route_behind_mount: body("/picky/file").await,
            }
        }

        fn assert_report(
            Report {
                route_state,
                mount_state,
                file_route_behind_mount,
            }: Report,
        ) -> Result<(), String> {
            for (label, got, expected) in [
                ("file route", route_state, "/file app route "),
                ("mounted app", mount_state, "/sub app "),
                (
                    "file route behind a mount",
                    file_route_behind_mount,
                    "/picky/file app route ",
                ),
            ] {
                if got != expected {
                    return Err(format!("{label}: expected {expected:?}, got {got:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:routing.auto-get-and-methods/test]
    #[tokio::test]
    async fn rendered_405_pages_keep_the_allow_header() -> Result<(), String> {
        struct Report {
            route_page: (u16, HeaderMap, String),
            app_page: (u16, HeaderMap, String),
            other_page: (u16, HeaderMap, String),
        }

        async fn produce() -> Report {
            let post_only =
                |pattern: &str| FsRoute::<()>::new(pattern).post(|_ctx| async { "saved" });
            let render = |ctx: Context<()>, err: poem::Error| async move {
                ctx.render_error(&err, rsx! { h1 { "{err}" } })
            };
            let client = App::<()>::new()
                .on_error(render)
                .fs_routes(
                    FsRouter::default()
                        .route(post_only("/route").with_error_handler(render))
                        .route(post_only("/app"))
                        .route(FsRoute::new("/broken").get(|_ctx| async {
                            Err::<String, poem::Error>(HttpError::internal("broken").into())
                        })),
                )
                .test_client();
            let get = async |path: &str| {
                let response = client.get(path).send().await.0;
                let head = (response.status().as_u16(), response.headers().clone());
                let page = response.into_body().into_string().await.unwrap();
                (head.0, head.1, page)
            };
            Report {
                route_page: get("/route").await,
                app_page: get("/app").await,
                other_page: get("/broken").await,
            }
        }

        fn assert_report(
            Report {
                route_page,
                app_page,
                other_page,
            }: Report,
        ) -> Result<(), String> {
            for (label, got, status, allow, title) in [
                ("route", route_page, 405, Some("POST"), "Method Not Allowed"),
                ("app", app_page, 405, Some("POST"), "Method Not Allowed"),
                ("other", other_page, 500, None, "broken"),
            ] {
                let (got_status, headers, page) = got;
                let got_allow = headers.get(header::ALLOW).and_then(|v| v.to_str().ok());
                if (got_status, got_allow) != (status, allow) {
                    return Err(format!(
                        "{label}: got {got_status} with Allow {got_allow:?}"
                    ));
                }
                if page != format!("<h1>{title}</h1>") {
                    return Err(format!("{label}: got the page {page:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:security.cors+1/test]
    #[tokio::test]
    async fn error_pages_keep_cors_headers_from_inside() -> Result<(), String> {
        struct Report {
            answers: Vec<(&'static str, String, HeaderMap)>,
        }

        async fn produce() -> Report {
            let partner_only =
                || cors(CorsConfig::default().allow_origin("https://partner.example"));
            let api: SharedMiddleware<()> = Arc::new(partner_only());
            let failing =
                |_ctx| async { Err::<String, poem::Error>(HttpError::internal("failed").into()) };
            let rethrowing = FsRoute::new("/rethrown")
                .get(failing)
                .with_middlewares(Arc::clone(&api))
                .with_error_handler(|_ctx, _err| async {
                    Err::<String, poem::Error>(HttpError::bad_request("raised anew").into())
                });
            let client = App::<()>::new()
                .not_found(|_ctx| async { page(StatusCode::NOT_FOUND, "missing".to_owned()) })
                .on_error(|_ctx, err| async move { page(err.status(), err.to_string()) })
                .mount_app("/sub", App::<()>::new().with(partner_only()))
                .fs_routes(
                    FsRouter::default()
                        .route(FsRoute::new("/api").get(failing).with_middlewares(api))
                        .route(rethrowing),
                )
                .test_client();
            let mut answers = Vec::new();
            for path in ["/api", "/rethrown", "/sub/missing"] {
                let request = client
                    .get(path)
                    .header(header::ORIGIN, "https://partner.example");
                let response = request.send().await.0;
                let headers = response.headers().clone();
                answers.push((
                    path,
                    response.into_body().into_string().await.unwrap(),
                    headers,
                ));
            }
            Report { answers }
        }

        fn assert_report(Report { answers }: Report) -> Result<(), String> {
            for (path, body, headers) in answers {
                let expected = match path {
                    "/api" => "failed",
                    "/rethrown" => "raised anew",
                    _ => "missing",
                };
                if body != expected {
                    return Err(format!("{path}: expected {expected:?}, got {body:?}"));
                }
                if !headers.contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                    || !headers.contains_key(header::VARY)
                {
                    return Err(format!("{path}: the partner cannot read this: {headers:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}
