use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use dioxus::prelude::Element;
use poem::endpoint::BoxEndpoint;
use poem::http::{StatusCode, Uri, header};
use poem::{Endpoint, IntoResponse, Request, Response};

use crate::app::{RenderExtensionsSnap, RequestHeadSnap};
use crate::error::HttpError;
use crate::fingerprint::AssetManifest;
use crate::fs_routes::{FromParams, MatchedParams};
use crate::info::ConnectionInfo;
use crate::layout::{LayoutChain, RouteConfig, RsxLayoutChain};
use crate::security::{CspNonce, CsrfToken, LazyCspNonce};
use crate::ssr::{
    ClientBootConfig, PreparedClientBoot, RenderOptions, SuspendedPage, render_page_with_assets,
};
use crate::streaming::{
    SuspenseCollector, render_streamed_partial_response, render_streaming_response,
};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
pub type RouteResult = poem::Result<Response>;

// [spec:frosh:req:ssr.context-layouts]
pub type PageRenderer<S> = Arc<dyn Fn(Context<S>) -> BoxFuture<'static, Element> + Send + Sync>;

#[derive(Clone)]
pub(crate) struct ErrorStateSlot<S>(pub(crate) Arc<Mutex<Option<S>>>);

impl<S: Clone> ErrorStateSlot<S> {
    pub(crate) fn update(&self, state: S) {
        if let Ok(mut guard) = self.0.lock() {
            *guard = Some(state);
        }
    }

    pub(crate) fn latest(&self) -> Option<S> {
        self.0.lock().ok().and_then(|g| g.clone())
    }
}

pub struct PlainResponse;
pub struct FallibleResponse;

pub trait IntoRouteResult<M> {
    fn into_route_result(self) -> RouteResult;
}

impl<T: IntoResponse> IntoRouteResult<PlainResponse> for T {
    fn into_route_result(self) -> RouteResult {
        let mut response = self.into_response();
        match response.extensions_mut().remove::<SuspendedPage>() {
            Some(suspended) => Err(suspended.into_error().into()),
            None => Ok(response),
        }
    }
}

impl<T: IntoResponse> IntoRouteResult<FallibleResponse> for poem::Result<T> {
    fn into_route_result(self) -> RouteResult {
        self.and_then(IntoRouteResult::<PlainResponse>::into_route_result)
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
    pub(crate) rsx_layouts: RsxLayoutChain<S>,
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
    // [spec:frosh:req:ssr.context-layouts]
    pub(crate) async fn run(
        self,
        mut req: Request,
        state: S,
        info: ConnectionInfo,
        layouts: LayoutChain,
        rsx_layouts: RsxLayoutChain<S>,
    ) -> RouteResult {
        if let Some(mw) = self.middlewares.get(self.index).cloned() {
            let next = Next {
                middlewares: Arc::clone(&self.middlewares),
                index: self.index + 1,
                terminal: Arc::clone(&self.terminal),
            };
            let ctx = Context::with_next_rsx(req, state, info, layouts, rsx_layouts, next);
            mw.call(ctx).await
        } else {
            req.extensions_mut().insert(RequestEnvelope {
                state,
                info,
                layouts,
                rsx_layouts,
            });
            self.terminal.call(req).await
        }
    }
}

pub struct Context<S = ()> {
    req: Request,
    state: S,
    state_dirty: bool,
    info: ConnectionInfo,
    layouts: LayoutChain,
    rsx_layouts: RsxLayoutChain<S>,
    page_renderer: Option<PageRenderer<S>>,
    next: Option<Next<S>>,
}

impl<S: Clone + Send + Sync + 'static> Context<S> {
    pub(crate) fn new_with_rsx(
        req: Request,
        state: S,
        info: ConnectionInfo,
        layouts: LayoutChain,
        rsx_layouts: RsxLayoutChain<S>,
    ) -> Self {
        Self {
            req,
            state,
            state_dirty: false,
            info,
            layouts,
            rsx_layouts,
            page_renderer: None,
            next: None,
        }
    }

    pub(crate) fn with_next_rsx(
        req: Request,
        state: S,
        info: ConnectionInfo,
        layouts: LayoutChain,
        rsx_layouts: RsxLayoutChain<S>,
        next: Next<S>,
    ) -> Self {
        Self {
            req,
            state,
            state_dirty: false,
            info,
            layouts,
            rsx_layouts,
            page_renderer: None,
            next: Some(next),
        }
    }

    pub(crate) fn with_page_renderer(mut self, renderer: Option<PageRenderer<S>>) -> Self {
        self.page_renderer = renderer;
        self
    }

    pub(crate) fn clone_for_render(&self) -> Self {
        let mut req = RequestHeadSnap::capture(&self.req).into_request();
        RenderExtensionsSnap::capture(&self.req).apply_to(&mut req);
        if let Some(slot) = self.req.extensions().get::<ErrorStateSlot<S>>() {
            req.extensions_mut().insert(slot.clone());
        }
        Self {
            req,
            state: self.state.clone(),
            state_dirty: false,
            info: self.info.clone(),
            layouts: self.layouts.clone(),
            rsx_layouts: self.rsx_layouts.clone(),
            page_renderer: None,
            next: None,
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

    pub fn query_param(&self, name: &str) -> Option<String> {
        let query = self.req.uri().query()?;
        for pair in query.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (k, v) = match pair.split_once('=') {
                Some((k, v)) => (k, v),
                None => (pair, ""),
            };
            if percent_decode(k) == name {
                return Some(percent_decode(v));
            }
        }
        None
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
            .map(|m| m.0.as_ref())
            .unwrap_or(&empty);
        T::from_params(map)
    }

    pub fn state(&self) -> &S {
        &self.state
    }

    pub fn state_mut(&mut self) -> &mut S {
        self.state_dirty = true;
        &mut self.state
    }

    pub fn info(&self) -> &ConnectionInfo {
        &self.info
    }

    pub fn layouts(&self) -> &LayoutChain {
        &self.layouts
    }

    pub fn rsx_layouts(&self) -> &RsxLayoutChain<S> {
        &self.rsx_layouts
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
        let ext = self.req.extensions();
        ext.get::<CspNonce>()
            .map(|n| n.0.as_str())
            .or_else(|| ext.get::<LazyCspNonce>().map(LazyCspNonce::get))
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

    pub(crate) fn into_parts(
        self,
    ) -> (
        Request,
        S,
        ConnectionInfo,
        LayoutChain,
        RsxLayoutChain<S>,
        Option<Next<S>>,
    ) {
        (
            self.req,
            self.state,
            self.info,
            self.layouts,
            self.rsx_layouts,
            self.next,
        )
    }

    // [spec:frosh:req:ssr.render-html+1]
    pub fn render(&self, element: Element) -> Response {
        self.render_with(element, RenderOptions::default())
    }

    fn asset_manifest(&self) -> AssetManifest {
        self.req
            .extensions()
            .get::<AssetManifest>()
            .cloned()
            .unwrap_or_default()
    }

    fn page_options(&self, mut options: RenderOptions) -> RenderOptions {
        if options.current_path.is_none() {
            options.current_path = Some(self.url().path().to_owned());
        }
        if options.csp_nonce.is_none() {
            options.csp_nonce = self.csp_nonce().map(ToOwned::to_owned);
        }
        if options.client_boot.is_none() && options.shared_client_boot.is_none() {
            if let Some(shared) = self.req.extensions().get::<Arc<PreparedClientBoot>>() {
                options.shared_client_boot = Some(Arc::clone(shared));
            } else if let Some(boot) = self.req.extensions().get::<ClientBootConfig>() {
                options.client_boot = Some(boot.clone());
            }
        }
        if self.rsx_layouts.has_app_wrapper()
            && !options.route_config.skip_app_wrapper
            && !self.is_partial()
        {
            options.ensure_doctype = true;
        }
        options
    }

    // [spec:frosh:req:ssr.context-layouts]
    pub fn render_with(&self, element: Element, options: RenderOptions) -> Response {
        let options = self.page_options(options);
        let manifest = self.asset_manifest();
        if self.is_partial() {
            crate::ssr::render_partial_response(element, &self.layouts, &manifest, options)
        } else {
            let composed = self.rsx_layouts.apply(self, element, &options.route_config);
            render_page_with_assets(composed, &self.layouts, &manifest, options)
        }
    }

    // [spec:frosh:req:ssr.context-layouts]
    pub async fn page(self) -> RouteResult {
        self.page_with(RenderOptions::default()).await
    }

    pub async fn page_with(mut self, options: RenderOptions) -> RouteResult {
        let Some(renderer) = self.page_renderer.take() else {
            return Err(HttpError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "route has no attached page component",
            )
            .into());
        };
        let render_ctx = self.clone_for_render();
        let element = renderer(self).await;
        Ok(render_ctx.render_with(element, options))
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
        let element = page.await;
        self.render(element)
    }

    // [spec:frosh:req:ssr.streaming-suspense]
    // [spec:frosh:req:ssr.streaming-pipeline]
    pub fn render_stream<F>(&self, build_shell: F) -> Response
    where
        F: FnOnce(&SuspenseCollector) -> Element,
    {
        let options = self.page_options(RenderOptions::default());
        let manifest = self.asset_manifest();
        if self.is_partial() {
            return render_streamed_partial_response(
                build_shell,
                &self.layouts,
                &manifest,
                options,
            );
        }
        let route_config = options.route_config.clone();
        let build_page = |suspense: &SuspenseCollector| {
            let shell = build_shell(suspense);
            self.rsx_layouts.apply(self, shell, &route_config)
        };
        render_streaming_response(build_page, &self.layouts, &manifest, options)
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
        if self.state_dirty
            && let Some(slot) = self.req.extensions().get::<ErrorStateSlot<S>>()
        {
            slot.update(self.state.clone());
        }
        match self.next {
            Some(next) => {
                next.run(
                    self.req,
                    self.state,
                    self.info,
                    self.layouts,
                    self.rsx_layouts,
                )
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

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn sanitize_redirect_target(path: &str) -> &str {
    if path.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return "/";
    }
    let trimmed = path.trim_start();
    if trimmed.is_empty()
        || trimmed.starts_with("//")
        || trimmed.starts_with("/\\")
        || trimmed.starts_with('\\')
    {
        return "/";
    }
    if let Some((scheme, _)) = trimmed.split_once(':')
        && !scheme.contains('/')
        && !scheme.eq_ignore_ascii_case("http")
        && !scheme.eq_ignore_ascii_case("https")
    {
        return "/";
    }
    trimmed
}
