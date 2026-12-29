use std::borrow::Cow;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use dioxus::prelude::Element;
use frosh_core::markers::disarm_html;
use poem::error::ResponseError;
use poem::http::{HeaderValue, StatusCode, Uri, header};
use poem::{IntoResponse, Request, Response};

use crate::app::{RenderExtensionsSnap, RequestHeadSnap};
use crate::chain::ErrorStateSlot;
pub use crate::chain::Next;
use crate::error::{HttpError, MethodNotAllowedError};
use crate::fingerprint::AssetManifest;
use crate::fs_routes::{FromParams, MatchedParams};
use crate::info::ConnectionInfo;
use crate::layout::{LayoutChain, RouteConfig, RsxLayoutChain};
use crate::partial_redirects::wants_partial;
use crate::request_path::RequestedUri;
use crate::security::{CspNonce, CsrfToken, LazyCspNonce};
use crate::ssr::{
    BrokenPage, ClientBootConfig, PreparedClientBoot, RenderOptions, html_response,
    render_page_with_assets, write_partial_body,
};
use crate::streaming::{
    PendingPartial, SuspenseCollector, render_streamed_partial_response, render_streaming_response,
};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
pub type RouteResult = poem::Result<Response>;

// [spec:frosh:req:ssr.context-layouts]
pub type PageRenderer<S> = Arc<dyn Fn(Context<S>) -> BoxFuture<'static, Element> + Send + Sync>;

pub struct PlainResponse;
pub struct FallibleResponse;

pub trait IntoRouteResult<M> {
    fn into_route_result(self) -> RouteResult;
}

impl<T: IntoResponse> IntoRouteResult<PlainResponse> for T {
    fn into_route_result(self) -> RouteResult {
        let mut response = self.into_response();
        match response.extensions_mut().remove::<BrokenPage>() {
            Some(broken) => Err(broken.into_error().into()),
            None => Ok(response),
        }
    }
}

impl<T: IntoResponse> IntoRouteResult<FallibleResponse> for poem::Result<T> {
    fn into_route_result(self) -> RouteResult {
        self.and_then(IntoRouteResult::<PlainResponse>::into_route_result)
    }
}

/// Renders what can still fail before the status is sent.
// [spec:frosh:req:app.panics]
pub(crate) async fn finish(outcome: RouteResult) -> RouteResult {
    let mut response = outcome?;
    if let Some(pending) = response.extensions_mut().remove::<PendingPartial>()
        && let Some(html) = pending.render().await
    {
        response.set_body(html);
    }
    Ok(response)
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
        Box::pin(async move { finish(fut.await.into_route_result()).await })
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
        Box::pin(async move { finish(fut.await.into_route_result()).await })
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
        Box::pin(async move { finish(fut.await.into_route_result()).await })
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
        let matched = self.req.extensions().get::<MatchedParams>()?;
        matched.0.get(name).map(String::as_str)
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
        wants_partial(self.req.headers())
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
            let requested = self.req.extensions().get::<RequestedUri>();
            let uri = requested.map_or(self.url(), |RequestedUri(uri)| uri);
            options.current_path = Some(uri.path().to_owned());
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
    // [spec:frosh:req:partials.layout-regions]
    pub fn render_with(&self, element: Element, options: RenderOptions) -> Response {
        let options = self.page_options(options);
        let manifest = self.asset_manifest();
        let composed = self.rsx_layouts.apply(self, element, &options.route_config);
        if self.is_partial() {
            crate::ssr::render_partial_response(composed, &self.layouts, &manifest, options)
        } else {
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

    /// Renders `element` with the error's status, and with the `Allow` header of a
    /// 405. A `poem::Error` hands out no other headers without being consumed.
    // [spec:frosh:req:ssr.shell-and-layouts]
    // [spec:frosh:req:routing.auto-get-and-methods]
    pub fn render_error(&self, err: &poem::Error, element: Element) -> Response {
        let mut options = RenderOptions::default().status(err.status());
        if let Some(not_allowed) = err.downcast_ref::<MethodNotAllowedError>() {
            options.headers = not_allowed.as_response().headers().clone();
        }
        self.render_with(element, options)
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
    // [spec:frosh:req:partials.layout-regions]
    pub fn render_stream<F>(&self, build_shell: F) -> Response
    where
        F: FnOnce(&SuspenseCollector) -> Element,
    {
        let options = self.page_options(RenderOptions::default());
        let manifest = self.asset_manifest();
        let route_config = options.route_config.clone();
        let build_page = |suspense: &SuspenseCollector| {
            let shell = build_shell(suspense);
            self.rsx_layouts.apply(self, shell, &route_config)
        };
        if self.is_partial() {
            render_streamed_partial_response(build_page, &self.layouts, &manifest, options)
        } else {
            render_streaming_response(build_page, &self.layouts, &manifest, options)
        }
    }

    // [spec:frosh:sem:app.layout-hooks]
    pub fn render_html(&self, body: impl Into<String>) -> Response {
        self.render_html_with(body, &RouteConfig::default())
    }

    pub fn render_html_with(&self, body: impl Into<String>, config: &RouteConfig) -> Response {
        let mut html = self.layouts.apply(disarm_html(body.into()), config);
        if self.is_partial() {
            html = write_partial_body(html, Vec::new(), Default::default(), Vec::new());
        }
        html_response(&RenderOptions::default(), html)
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

    // [spec:frosh:req:app.redirect-safety+1]
    pub fn redirect(&self, path: &str, status: StatusCode) -> Response {
        let target = encode_uri(sanitize_redirect_target(path));
        match HeaderValue::from_str(&target) {
            Ok(location) => Response::builder()
                .status(status)
                .header(header::LOCATION, location)
                .finish(),
            Err(_) => Response::builder()
                .status(StatusCode::INTERNAL_SERVER_ERROR)
                .finish(),
        }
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
    let trimmed = path.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("//")
        || trimmed.starts_with("/\\")
        || trimmed.starts_with('\\')
    {
        return "/";
    }
    if let Some((scheme, rest)) = trimmed.split_once(':')
        && !scheme.contains(['/', '?', '#'])
        && !is_http_url(scheme, rest)
    {
        return "/";
    }
    trimmed
}

/// Browsers repair `https:host`, `https:/host` and `https://\host` into a URL that
/// leaves the site, and end the host at a backslash. A check that ran before the
/// redirect may read such a target differently, so only the plain form passes.
pub(crate) fn is_http_url(scheme: &str, rest: &str) -> bool {
    let Some(address) = rest.strip_prefix("//") else {
        return false;
    };
    let authority = address.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit('@').next().unwrap_or_default();
    (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        && !host.is_empty()
        && !host.starts_with(':')
        && !authority.contains(['\\', ' '])
}

/// Percent-encodes what a URI cannot hold. Escapes already in `target` stay.
pub(crate) fn encode_uri(target: &str) -> Cow<'_, str> {
    let fits = |b: u8| b.is_ascii_graphic() && !b"\"<>\\^`{|}".contains(&b);
    if target.bytes().all(fits) {
        return Cow::Borrowed(target);
    }
    let mut encoded = String::with_capacity(target.len() * 2);
    for byte in target.bytes() {
        if fits(byte) {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    Cow::Owned(encoded)
}
