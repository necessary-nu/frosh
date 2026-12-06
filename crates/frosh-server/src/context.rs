use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use dioxus::prelude::Element;
use poem::endpoint::BoxEndpoint;
use poem::http::{StatusCode, Uri, header};
use poem::{Endpoint, IntoResponse, Request, Response};

use crate::error::HttpError;
use crate::fingerprint::AssetManifest;
use crate::fs_routes::{FromParams, MatchedParams};
use crate::info::ConnectionInfo;
use crate::layout::{LayoutChain, RouteConfig};
use crate::security::{CspNonce, CsrfToken};
use crate::ssr::{RenderOptions, render_page_with_assets};
use crate::streaming::{SuspenseCollector, render_async_page, render_streaming_response};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
pub type RouteResult = poem::Result<Response>;

pub struct PlainResponse;
pub struct FallibleResponse;

pub trait IntoRouteResult<M> {
    fn into_route_result(self) -> RouteResult;
}

impl<T: IntoResponse> IntoRouteResult<PlainResponse> for T {
    fn into_route_result(self) -> RouteResult {
        Ok(self.into_response())
    }
}

impl<T: IntoResponse> IntoRouteResult<FallibleResponse> for poem::Result<T> {
    fn into_route_result(self) -> RouteResult {
        self.map(IntoResponse::into_response)
    }
}

pub trait Handler<S>: Send + Sync + 'static {
    fn call(&self, ctx: Context<S>) -> BoxFuture<'static, RouteResult>;
}

pub(crate) struct FnHandler<F, M> {
    f: F,
    _marker: std::marker::PhantomData<fn() -> M>,
}

impl<F, M> FnHandler<F, M> {
    pub(crate) fn new(f: F) -> Self {
        Self {
            f,
            _marker: std::marker::PhantomData,
        }
    }
}

impl<S, F, Fut, R, M> Handler<S> for FnHandler<F, M>
where
    S: Send + Sync + 'static,
    M: 'static,
    F: Fn(Context<S>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = R> + Send + 'static,
    R: IntoRouteResult<M>,
{
    fn call(&self, ctx: Context<S>) -> BoxFuture<'static, RouteResult> {
        let fut = (self.f)(ctx);
        Box::pin(async move { fut.await.into_route_result() })
    }
}

pub trait ErrorHandler<S>: Send + Sync + 'static {
    fn call(&self, ctx: Context<S>, err: poem::Error) -> BoxFuture<'static, RouteResult>;
}

pub(crate) struct FnErrorHandler<F, M> {
    f: F,
    _marker: std::marker::PhantomData<fn() -> M>,
}

impl<F, M> FnErrorHandler<F, M> {
    pub(crate) fn new(f: F) -> Self {
        Self {
            f,
            _marker: std::marker::PhantomData,
        }
    }
}

impl<S, F, Fut, R, M> ErrorHandler<S> for FnErrorHandler<F, M>
where
    S: Send + Sync + 'static,
    M: 'static,
    F: Fn(Context<S>, poem::Error) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = R> + Send + 'static,
    R: IntoRouteResult<M>,
{
    fn call(&self, ctx: Context<S>, err: poem::Error) -> BoxFuture<'static, RouteResult> {
        let fut = (self.f)(ctx, err);
        Box::pin(async move { fut.await.into_route_result() })
    }
}

pub trait Middleware<S>: Send + Sync + 'static {
    fn call(&self, ctx: Context<S>) -> BoxFuture<'static, RouteResult>;
}

pub(crate) struct FnMiddleware<F, M> {
    f: F,
    _marker: std::marker::PhantomData<fn() -> M>,
}

impl<F, M> FnMiddleware<F, M> {
    pub(crate) fn new(f: F) -> Self {
        Self {
            f,
            _marker: std::marker::PhantomData,
        }
    }
}

impl<S, F, Fut, R, M> Middleware<S> for FnMiddleware<F, M>
where
    S: Send + Sync + 'static,
    M: 'static,
    F: Fn(Context<S>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = R> + Send + 'static,
    R: IntoRouteResult<M>,
{
    fn call(&self, ctx: Context<S>) -> BoxFuture<'static, RouteResult> {
        let fut = (self.f)(ctx);
        Box::pin(async move { fut.await.into_route_result() })
    }
}

#[derive(Clone)]
pub(crate) struct RequestEnvelope<S> {
    pub(crate) state: S,
    pub(crate) info: ConnectionInfo,
    pub(crate) layouts: LayoutChain,
}

pub struct Next<S> {
    middlewares: Arc<[Arc<dyn Middleware<S>>]>,
    index: usize,
    terminal: Arc<BoxEndpoint<'static>>,
}

impl<S: Clone + Send + Sync + 'static> Next<S> {
    pub(crate) fn new(
        middlewares: Arc<[Arc<dyn Middleware<S>>]>,
        terminal: Arc<BoxEndpoint<'static>>,
    ) -> Self {
        Self {
            middlewares,
            index: 0,
            terminal,
        }
    }

    // [spec:frosh:req:app.middleware-chain]
    pub(crate) async fn run(
        self,
        mut req: Request,
        state: S,
        info: ConnectionInfo,
        layouts: LayoutChain,
    ) -> RouteResult {
        if let Some(mw) = self.middlewares.get(self.index).cloned() {
            let next = Next {
                middlewares: Arc::clone(&self.middlewares),
                index: self.index + 1,
                terminal: Arc::clone(&self.terminal),
            };
            let ctx = Context::with_next(req, state, info, layouts, next);
            mw.call(ctx).await
        } else {
            req.extensions_mut().insert(RequestEnvelope {
                state,
                info,
                layouts,
            });
            self.terminal.call(req).await
        }
    }
}

pub struct Context<S = ()> {
    req: Request,
    state: S,
    info: ConnectionInfo,
    layouts: LayoutChain,
    next: Option<Next<S>>,
}

impl<S: Clone + Send + Sync + 'static> Context<S> {
    pub(crate) fn new(req: Request, state: S, info: ConnectionInfo, layouts: LayoutChain) -> Self {
        Self {
            req,
            state,
            info,
            layouts,
            next: None,
        }
    }

    pub(crate) fn with_next(
        req: Request,
        state: S,
        info: ConnectionInfo,
        layouts: LayoutChain,
        next: Next<S>,
    ) -> Self {
        Self {
            req,
            state,
            info,
            layouts,
            next: Some(next),
        }
    }

    pub fn req(&self) -> &Request {
        &self.req
    }

    pub fn req_mut(&mut self) -> &mut Request {
        &mut self.req
    }

    pub fn url(&self) -> &Uri {
        self.req.uri()
    }

    pub fn param(&self, name: &str) -> Option<&str> {
        if let Some(matched) = self.req.extensions().get::<MatchedParams>()
            && let Some(val) = matched.0.get(name)
        {
            return Some(val.as_str());
        }
        self.req.raw_path_param(name)
    }

    // [spec:frosh:req:routing.typed-params]
    pub fn typed_params<T: FromParams>(&self) -> Result<T, HttpError> {
        let empty = std::collections::HashMap::new();
        let map = self
            .req
            .extensions()
            .get::<MatchedParams>()
            .map(|m| &m.0)
            .unwrap_or(&empty);
        T::from_params(map)
    }

    pub fn state(&self) -> &S {
        &self.state
    }

    pub fn state_mut(&mut self) -> &mut S {
        &mut self.state
    }

    pub fn info(&self) -> &ConnectionInfo {
        &self.info
    }

    pub fn layouts(&self) -> &LayoutChain {
        &self.layouts
    }

    // [spec:frosh:req:partials.server-protocol]
    pub fn is_partial(&self) -> bool {
        self.req
            .headers()
            .get("frosh-partial")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
    }

    pub fn csrf_token(&self) -> Option<&str> {
        self.req
            .extensions()
            .get::<CsrfToken>()
            .map(|t| t.0.as_str())
    }

    pub fn csp_nonce(&self) -> Option<&str> {
        self.req
            .extensions()
            .get::<CspNonce>()
            .map(|n| n.0.as_str())
    }

    pub fn trace_context(&self) -> Option<&crate::otel::TraceContext> {
        self.req.extensions().get::<crate::otel::TraceContext>()
    }

    pub fn asset(&self, path: &str) -> String {
        self.req
            .extensions()
            .get::<AssetManifest>()
            .map(|m| m.asset(path))
            .unwrap_or_else(|| path.to_owned())
    }

    pub fn asset_srcset(&self, srcset: &str) -> String {
        self.req
            .extensions()
            .get::<AssetManifest>()
            .map(|m| m.asset_srcset(srcset))
            .unwrap_or_else(|| srcset.to_owned())
    }

    pub(crate) fn into_parts(self) -> (Request, S, ConnectionInfo, LayoutChain, Option<Next<S>>) {
        (self.req, self.state, self.info, self.layouts, self.next)
    }

    // [spec:frosh:req:ssr.render-html]
    pub fn render(&self, element: Element) -> Response {
        self.render_with(element, RenderOptions::default())
    }

    pub fn render_with(&self, element: Element, mut options: RenderOptions) -> Response {
        if options.current_path.is_none() {
            options.current_path = Some(self.url().path().to_owned());
        }
        if options.csp_nonce.is_none() {
            options.csp_nonce = self.csp_nonce().map(ToOwned::to_owned);
        }
        if options.client_boot.is_none() {
            options.client_boot = self
                .req
                .extensions()
                .get::<crate::ssr::ClientBootConfig>()
                .cloned();
        }
        let empty = AssetManifest::default();
        let manifest = self
            .req
            .extensions()
            .get::<AssetManifest>()
            .unwrap_or(&empty);
        if self.is_partial() {
            crate::ssr::render_partial_response(element, &self.layouts, manifest, options)
        } else {
            render_page_with_assets(element, &self.layouts, manifest, options)
        }
    }

    // [spec:frosh:req:ssr.shell-and-layouts]
    pub fn render_error(&self, err: &poem::Error, element: Element) -> Response {
        self.render_with(element, RenderOptions::default().status(err.status()))
    }

    // [spec:frosh:req:ssr.async-pages]
    pub async fn render_async<Fut>(&self, page: Fut) -> Response
    where
        Fut: Future<Output = Element>,
    {
        let empty = AssetManifest::default();
        let manifest = self
            .req
            .extensions()
            .get::<AssetManifest>()
            .unwrap_or(&empty);
        render_async_page(page, &self.layouts, manifest, RenderOptions::default()).await
    }

    // [spec:frosh:req:ssr.streaming-suspense]
    pub fn render_stream<F>(&self, build_shell: F) -> Response
    where
        F: FnOnce(&SuspenseCollector) -> Element,
    {
        let empty = AssetManifest::default();
        let manifest = self
            .req
            .extensions()
            .get::<AssetManifest>()
            .unwrap_or(&empty);
        render_streaming_response(
            build_shell,
            &self.layouts,
            manifest,
            RenderOptions::default(),
        )
    }

    // [spec:frosh:sem:app.layout-hooks]
    pub fn render_html(&self, body: impl Into<String>) -> Response {
        self.render_html_with(body, &RouteConfig::default())
    }

    pub fn render_html_with(&self, body: impl Into<String>, config: &RouteConfig) -> Response {
        let html = self.layouts.apply(body.into(), config);
        Response::builder()
            .status(StatusCode::OK)
            .content_type("text/html; charset=utf-8")
            .body(html)
    }

    // [spec:frosh:req:app.middleware-chain]
    pub async fn next(self) -> RouteResult {
        match self.next {
            Some(next) => {
                next.run(self.req, self.state, self.info, self.layouts)
                    .await
            }
            None => Err(poem::Error::from_status(StatusCode::NOT_FOUND)),
        }
    }

    // [spec:frosh:req:app.redirect-safety]
    pub fn redirect(&self, path: &str, status: StatusCode) -> Response {
        let location = sanitize_redirect_target(path);
        Response::builder()
            .status(status)
            .header(header::LOCATION, location)
            .finish()
    }
}

fn sanitize_redirect_target(path: &str) -> &str {
    if path.starts_with("//") { "/" } else { path }
}
