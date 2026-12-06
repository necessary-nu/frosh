use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;

use dioxus::prelude::Element;
use poem::http::{Method, StatusCode};
use poem::{Body, Endpoint, EndpointExt, Request, Response};

use crate::context::{
    Context, ErrorHandler, ErrorStateSlot, FnErrorHandler, FnHandler, Handler, IntoRouteResult,
    Next, PageRenderer, RequestEnvelope, copy_render_extensions,
};
use crate::error::{HttpError, MethodNotAllowedError};
use crate::info::ConnectionInfo;
use crate::layout::{LayoutChain, RsxLayoutChain};
use crate::middleware_list::{IntoMiddlewareStack, SharedMiddleware};

#[derive(Clone, Debug, Default)]
pub(crate) struct MatchedParams(pub(crate) HashMap<String, String>);

// [spec:frosh:req:routing.typed-params]
pub trait FromParams: Sized {
    fn from_params(params: &HashMap<String, String>) -> Result<Self, HttpError>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PatternSegment {
    Static(String),
    Dynamic(String),
    Optional(String),
    CatchAll(String),
}

// [spec:frosh:req:routing.optional-segments]
fn parse_pattern(pattern: &str) -> Vec<PatternSegment> {
    let trimmed = pattern.trim_matches('/');
    if trimmed.is_empty() {
        return Vec::new();
    }
    trimmed
        .split('/')
        .map(|part| {
            if let Some(name) = part.strip_prefix('*') {
                PatternSegment::CatchAll(name.to_owned())
            } else if let Some(name) = part.strip_prefix(':').and_then(|s| s.strip_suffix('?')) {
                PatternSegment::Optional(name.to_owned())
            } else if let Some(name) = part.strip_prefix(':') {
                PatternSegment::Dynamic(name.to_owned())
            } else {
                PatternSegment::Static(part.to_owned())
            }
        })
        .collect()
}

fn segment_rank(seg: &PatternSegment) -> u8 {
    match seg {
        PatternSegment::Static(_) => 0,
        PatternSegment::Dynamic(_) => 1,
        PatternSegment::Optional(_) => 2,
        PatternSegment::CatchAll(_) => 3,
    }
}

// [spec:frosh:sem:routing.specificity]
fn compare_patterns(a: &[PatternSegment], b: &[PatternSegment]) -> std::cmp::Ordering {
    for (sa, sb) in a.iter().zip(b.iter()) {
        let ord = segment_rank(sa).cmp(&segment_rank(sb));
        if ord != std::cmp::Ordering::Equal {
            return ord;
        }
    }
    let a_has_catchall = matches!(a.last(), Some(PatternSegment::CatchAll(_)));
    let b_has_catchall = matches!(b.last(), Some(PatternSegment::CatchAll(_)));
    a_has_catchall
        .cmp(&b_has_catchall)
        .then_with(|| a.len().cmp(&b.len()))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct MatchScore {
    trace: Vec<u8>,
    omitted_optionals: usize,
}

impl Ord for MatchScore {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.trace
            .cmp(&other.trace)
            .then_with(|| self.omitted_optionals.cmp(&other.omitted_optionals))
    }
}

impl PartialOrd for MatchScore {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode_segment(raw: &str) -> String {
    if !raw.contains('%') {
        return raw.to_owned();
    }
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            decoded.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        decoded.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(decoded).unwrap_or_else(|_| raw.to_owned())
}

// [spec:frosh:req:routing.optional-segments]
fn match_pattern(
    pattern: &[PatternSegment],
    path: &str,
) -> Option<(HashMap<String, String>, MatchScore)> {
    let trimmed = path.trim_matches('/');
    let decoded_parts: Vec<String> = if trimmed.is_empty() {
        Vec::new()
    } else {
        trimmed.split('/').map(percent_decode_segment).collect()
    };
    let req_parts: Vec<&str> = decoded_parts.iter().map(String::as_str).collect();

    fn recurse(
        pattern: &[PatternSegment],
        req_parts: &[&str],
        p_idx: usize,
        r_idx: usize,
        params: &mut HashMap<String, String>,
        trace: &mut Vec<u8>,
        omitted: usize,
    ) -> Option<(HashMap<String, String>, MatchScore)> {
        if p_idx == pattern.len() {
            return if r_idx == req_parts.len() {
                Some((
                    params.clone(),
                    MatchScore {
                        trace: trace.clone(),
                        omitted_optionals: omitted,
                    },
                ))
            } else {
                None
            };
        }

        match &pattern[p_idx] {
            PatternSegment::Static(expected) => {
                let actual = *req_parts.get(r_idx)?;
                if actual != expected {
                    return None;
                }
                trace.push(0);
                let res = recurse(
                    pattern,
                    req_parts,
                    p_idx + 1,
                    r_idx + 1,
                    params,
                    trace,
                    omitted,
                );
                trace.pop();
                res
            }
            PatternSegment::Dynamic(name) => {
                let val = *req_parts.get(r_idx)?;
                let prev = params.insert(name.clone(), val.to_owned());
                trace.push(1);
                let res = recurse(
                    pattern,
                    req_parts,
                    p_idx + 1,
                    r_idx + 1,
                    params,
                    trace,
                    omitted,
                );
                trace.pop();
                match prev {
                    Some(v) => {
                        params.insert(name.clone(), v);
                    }
                    None => {
                        params.remove(name);
                    }
                }
                res
            }
            PatternSegment::Optional(name) => {
                let mut best: Option<(HashMap<String, String>, MatchScore)> = None;

                if let Some(cand) = recurse(
                    pattern,
                    req_parts,
                    p_idx + 1,
                    r_idx,
                    params,
                    trace,
                    omitted + 1,
                ) {
                    best = Some(cand);
                }

                if let Some(&val) = req_parts.get(r_idx) {
                    let prev = params.insert(name.clone(), val.to_owned());
                    trace.push(2);
                    if let Some(cand) = recurse(
                        pattern,
                        req_parts,
                        p_idx + 1,
                        r_idx + 1,
                        params,
                        trace,
                        omitted,
                    ) {
                        let replace = match &best {
                            None => true,
                            Some((_, best_score)) => cand.1 < *best_score,
                        };
                        if replace {
                            best = Some(cand);
                        }
                    }
                    trace.pop();
                    match prev {
                        Some(v) => {
                            params.insert(name.clone(), v);
                        }
                        None => {
                            params.remove(name);
                        }
                    }
                }

                best
            }
            PatternSegment::CatchAll(name) => {
                if r_idx >= req_parts.len() {
                    return None;
                }
                let prev = params.insert(name.clone(), req_parts[r_idx..].join("/"));
                let added = req_parts.len() - r_idx;
                for _ in 0..added {
                    trace.push(3);
                }
                let res = Some((
                    params.clone(),
                    MatchScore {
                        trace: trace.clone(),
                        omitted_optionals: omitted,
                    },
                ));
                for _ in 0..added {
                    trace.pop();
                }
                match prev {
                    Some(v) => {
                        params.insert(name.clone(), v);
                    }
                    None => {
                        params.remove(name);
                    }
                }
                res
            }
        }
    }

    let mut params = HashMap::new();
    let mut trace = Vec::new();
    recurse(pattern, &req_parts, 0, 0, &mut params, &mut trace, 0)
}

pub struct FsRoute<S = ()> {
    pattern: String,
    segments: Vec<PatternSegment>,
    methods: HashMap<Method, Arc<dyn Handler<S>>>,
    page_renderer: Option<PageRenderer<S>>,
    middlewares: Vec<SharedMiddleware<S>>,
    layouts: LayoutChain,
    rsx_layouts: RsxLayoutChain<S>,
    error_handler: Option<Arc<dyn ErrorHandler<S>>>,
}

impl<S: Clone + Send + Sync + 'static> FsRoute<S> {
    pub fn new(pattern: &str) -> Self {
        Self {
            pattern: pattern.to_owned(),
            segments: parse_pattern(pattern),
            methods: HashMap::new(),
            page_renderer: None,
            middlewares: Vec::new(),
            layouts: LayoutChain::default(),
            rsx_layouts: RsxLayoutChain::default(),
            error_handler: None,
        }
    }

    // [spec:frosh:req:routing.auto-get-and-methods]
    // [spec:frosh:req:ssr.context-layouts]
    pub fn page<F, Fut>(pattern: &str, page_fn: F) -> Self
    where
        F: Fn(Context<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Element> + Send + 'static,
    {
        Self::new(pattern).with_page(page_fn)
    }

    // [spec:frosh:req:ssr.context-layouts]
    pub fn with_page<F, Fut>(mut self, page_fn: F) -> Self
    where
        F: Fn(Context<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Element> + Send + 'static,
    {
        let page_fn = Arc::new(page_fn);
        self.page_renderer = Some(Arc::new(move |ctx: Context<S>| {
            let page_fn = Arc::clone(&page_fn);
            Box::pin(async move { page_fn(ctx).await })
        }));
        self
    }

    pub fn method<F, Fut, R, M>(mut self, method: Method, handler: F) -> Self
    where
        F: Fn(Context<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: IntoRouteResult<M>,
        M: 'static,
    {
        self.methods
            .insert(method, Arc::new(FnHandler::new(handler)));
        self
    }

    pub fn get<F, Fut, R, M>(self, handler: F) -> Self
    where
        F: Fn(Context<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: IntoRouteResult<M>,
        M: 'static,
    {
        self.method(Method::GET, handler)
    }

    pub fn post<F, Fut, R, M>(self, handler: F) -> Self
    where
        F: Fn(Context<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: IntoRouteResult<M>,
        M: 'static,
    {
        self.method(Method::POST, handler)
    }

    pub fn put<F, Fut, R, M>(self, handler: F) -> Self
    where
        F: Fn(Context<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: IntoRouteResult<M>,
        M: 'static,
    {
        self.method(Method::PUT, handler)
    }

    pub fn delete<F, Fut, R, M>(self, handler: F) -> Self
    where
        F: Fn(Context<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: IntoRouteResult<M>,
        M: 'static,
    {
        self.method(Method::DELETE, handler)
    }

    pub fn with_middlewares(mut self, stack: impl IntoMiddlewareStack<S>) -> Self {
        self.middlewares.extend(stack.into_middleware_stack());
        self
    }

    pub fn with_app_wrapper(
        mut self,
        wrapper: impl Fn(String) -> String + Send + Sync + 'static,
    ) -> Self {
        self.layouts.set_app_wrapper(wrapper);
        self
    }

    pub fn with_layout(
        mut self,
        layout: impl Fn(String) -> String + Send + Sync + 'static,
    ) -> Self {
        self.layouts.push_layout(layout);
        self
    }

    // [spec:frosh:req:ssr.context-layouts]
    pub fn with_rsx_app_wrapper(
        mut self,
        wrapper: impl Fn(&Context<S>, Element) -> Element + Send + Sync + 'static,
    ) -> Self {
        self.rsx_layouts.set_app_wrapper(wrapper);
        self
    }

    // [spec:frosh:req:ssr.context-layouts]
    pub fn with_rsx_layout(
        mut self,
        layout: impl Fn(&Context<S>, Element) -> Element + Send + Sync + 'static,
    ) -> Self {
        self.rsx_layouts.push_layout(layout);
        self
    }

    pub fn with_error_handler<F, Fut, R, M>(mut self, handler: F) -> Self
    where
        F: Fn(Context<S>, poem::Error) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: IntoRouteResult<M>,
        M: 'static,
    {
        self.error_handler = Some(Arc::new(FnErrorHandler::new(handler)));
        self
    }

    fn allowed_methods(&self) -> Vec<String> {
        const ORDER: [Method; 6] = [
            Method::GET,
            Method::HEAD,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
        ];
        let mut allowed = Vec::new();
        let has_get = self.methods.contains_key(&Method::GET) || self.page_renderer.is_some();
        for m in &ORDER {
            if self.methods.contains_key(m)
                || (*m == Method::GET && has_get)
                || (*m == Method::HEAD && has_get)
            {
                allowed.push(m.as_str().to_owned());
            }
        }
        allowed
    }

    pub fn pattern(&self) -> &str {
        &self.pattern
    }
}

pub struct FsRouter<S = ()> {
    routes: Vec<Arc<FsRoute<S>>>,
}

impl<S> Default for FsRouter<S> {
    fn default() -> Self {
        Self { routes: Vec::new() }
    }
}

impl<S: Clone + Send + Sync + 'static> FsRouter<S> {
    pub fn route(mut self, route: FsRoute<S>) -> Self {
        self.routes.push(Arc::new(route));
        self
    }

    pub(crate) fn into_endpoint(
        mut self,
        initial_state: S,
        trust_proxy: bool,
        app_layouts: LayoutChain,
        app_rsx_layouts: RsxLayoutChain<S>,
    ) -> poem::endpoint::BoxEndpoint<'static> {
        self.routes
            .sort_by(|a, b| compare_patterns(&a.segments, &b.segments));
        FsRouterEndpoint {
            routes: Arc::from(self.routes),
            initial_state,
            trust_proxy,
            app_layouts,
            app_rsx_layouts,
        }
        .boxed()
    }
}

struct FsRouteLeaf<S> {
    route: Arc<FsRoute<S>>,
}

impl<S: Clone + Send + Sync + 'static> Endpoint for FsRouteLeaf<S> {
    type Output = Response;

    // [spec:frosh:req:routing.auto-get-and-methods]
    // [spec:frosh:req:ssr.context-layouts]
    async fn call(&self, mut req: Request) -> poem::Result<Self::Output> {
        let env = req
            .extensions_mut()
            .remove::<RequestEnvelope<S>>()
            .ok_or_else(|| poem::Error::from_status(StatusCode::INTERNAL_SERVER_ERROR))?;

        let method = req.method().clone();
        if let Some(handler) = self.route.methods.get(&method) {
            let ctx = Context::new_with_rsx(req, env.state, env.info, env.layouts, env.rsx_layouts)
                .with_page_renderer(self.route.page_renderer.clone());
            return handler.call(ctx).await;
        }
        if method == Method::GET && self.route.page_renderer.is_some() {
            let ctx = Context::new_with_rsx(req, env.state, env.info, env.layouts, env.rsx_layouts)
                .with_page_renderer(self.route.page_renderer.clone());
            return ctx.page().await;
        }
        if method == Method::HEAD {
            if let Some(get_handler) = self.route.methods.get(&Method::GET) {
                let ctx =
                    Context::new_with_rsx(req, env.state, env.info, env.layouts, env.rsx_layouts)
                        .with_page_renderer(self.route.page_renderer.clone());
                let mut resp = get_handler.call(ctx).await?;
                resp.set_body(Body::empty());
                return Ok(resp);
            }
            if self.route.page_renderer.is_some() {
                let ctx =
                    Context::new_with_rsx(req, env.state, env.info, env.layouts, env.rsx_layouts)
                        .with_page_renderer(self.route.page_renderer.clone());
                let mut resp = ctx.page().await?;
                resp.set_body(Body::empty());
                return Ok(resp);
            }
        }

        Err(MethodNotAllowedError::new(self.route.allowed_methods()).into())
    }
}

struct FsRouterEndpoint<S> {
    routes: Arc<[Arc<FsRoute<S>>]>,
    initial_state: S,
    trust_proxy: bool,
    app_layouts: LayoutChain,
    app_rsx_layouts: RsxLayoutChain<S>,
}

impl<S: Clone + Send + Sync + 'static> Endpoint for FsRouterEndpoint<S> {
    type Output = Response;

    // [spec:frosh:sem:routing.specificity]
    // [spec:frosh:req:ssr.context-layouts]
    async fn call(&self, mut req: Request) -> poem::Result<Self::Output> {
        let path = req.uri().path().to_owned();
        let matched = self
            .routes
            .iter()
            .filter_map(|route| {
                match_pattern(&route.segments, &path)
                    .map(|(params, score)| (Arc::clone(route), params, score))
            })
            .min_by(|a, b| a.2.cmp(&b.2))
            .map(|(route, params, _)| (route, params));

        let Some((route, params)) = matched else {
            return Err(poem::error::NotFoundError.into());
        };

        let (state, info, inherited_layouts, inherited_rsx_layouts) =
            if let Some(env) = req.extensions_mut().remove::<RequestEnvelope<S>>() {
                (env.state, env.info, env.layouts, env.rsx_layouts)
            } else {
                let info = ConnectionInfo::from_request(&req, self.trust_proxy);
                (
                    self.initial_state.clone(),
                    info,
                    self.app_layouts.clone(),
                    self.app_rsx_layouts.clone(),
                )
            };

        let merged_layouts = inherited_layouts.extend(&route.layouts);
        let merged_rsx_layouts = inherited_rsx_layouts.extend(&route.rsx_layouts);
        req.extensions_mut().insert(MatchedParams(params));

        let state_slot = req
            .extensions()
            .get::<ErrorStateSlot<S>>()
            .cloned()
            .unwrap_or_else(|| {
                let slot = ErrorStateSlot(Arc::new(std::sync::Mutex::new(Some(state.clone()))));
                req.extensions_mut().insert(slot.clone());
                slot
            });
        state_slot.update(state.clone());

        let fallback_req = if route.error_handler.is_some() {
            let mut fb = crate::app::clone_request_head(&req);
            copy_render_extensions::<S>(&req, &mut fb);
            Some(fb)
        } else {
            None
        };

        let leaf = FsRouteLeaf {
            route: Arc::clone(&route),
        };
        let next = Next::new(Arc::from(route.middlewares.clone()), Arc::new(leaf.boxed()));
        match next
            .run(
                req,
                state.clone(),
                info.clone(),
                merged_layouts.clone(),
                merged_rsx_layouts.clone(),
            )
            .await
        {
            Ok(resp) => Ok(resp),
            Err(err) => {
                if let Some(eh) = &route.error_handler {
                    let err_req = fallback_req.expect("captured when error_handler is set");
                    let latest_state = state_slot.latest().unwrap_or(state);
                    let ctx = Context::new_with_rsx(
                        err_req,
                        latest_state,
                        info,
                        merged_layouts,
                        merged_rsx_layouts,
                    );
                    eh.call(ctx, err).await
                } else {
                    Err(err)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use dioxus::prelude::*;
    use poem::Response;
    use poem::http::{StatusCode, header};

    use crate::{App, Context, FromParams, FsRoute, FsRouter, HttpError, middleware_fn};

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct BlogSlugParams {
        slug: String,
    }

    impl FromParams for BlogSlugParams {
        fn from_params(params: &HashMap<String, String>) -> Result<Self, HttpError> {
            Ok(Self {
                slug: params
                    .get("slug")
                    .cloned()
                    .ok_or_else(|| HttpError::new(StatusCode::BAD_REQUEST, "missing slug"))?,
            })
        }
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct DocsPathParams {
        path: String,
    }

    impl FromParams for DocsPathParams {
        fn from_params(params: &HashMap<String, String>) -> Result<Self, HttpError> {
            Ok(Self {
                path: params
                    .get("path")
                    .cloned()
                    .ok_or_else(|| HttpError::new(StatusCode::BAD_REQUEST, "missing path"))?,
            })
        }
    }

    // [spec:frosh:req:routing.typed-params/test]
    // [spec:frosh:sem:routing.specificity/test]
    #[tokio::test]
    async fn specificity_and_typed_params_dispatch() {
        let group_mw = middleware_fn(|mut ctx: Context<Vec<&'static str>>| async move {
            ctx.state_mut().push("group");
            ctx.next().await
        });

        let router = FsRouter::<Vec<&'static str>>::default()
            .route(FsRoute::new("/blog/*path").get(|ctx| async move {
                let p = ctx.typed_params::<DocsPathParams>()?;
                Ok(format!("catchall:{}", p.path))
            }))
            .route(
                FsRoute::new("/blog/:slug")
                    .with_middlewares(group_mw)
                    .with_layout(|inner| format!("<group>{inner}</group>"))
                    .get(|ctx| async move {
                        let p = ctx.typed_params::<BlogSlugParams>()?;
                        let mw = ctx.state().join(",");
                        Ok(ctx.render_html(format!("slug:{}:{mw}", p.slug)))
                    }),
            )
            .route(FsRoute::new("/blog/featured").get(|_ctx| async { "static:featured" }));

        let client = App::<Vec<&'static str>>::new()
            .layout(|inner| format!("<root>{inner}</root>"))
            .fs_routes(router)
            .test_client();

        let stat = client.get("/blog/featured").send().await;
        stat.assert_status_is_ok();
        stat.assert_text("static:featured").await;

        let dyn_res = client.get("/blog/hello-world").send().await;
        dyn_res.assert_status_is_ok();
        dyn_res
            .assert_text("<root><group>slug:hello-world:group</group></root>")
            .await;

        let catch = client.get("/blog/2026/12/deep").send().await;
        catch.assert_status_is_ok();
        catch.assert_text("catchall:2026/12/deep").await;
    }

    // [spec:frosh:req:routing.auto-get-and-methods/test]
    #[tokio::test]
    async fn auto_get_page_and_scoped_405_error() {
        let router = FsRouter::<()>::default()
            .route(FsRoute::page("/about", |_ctx| async {
                rsx! { h1 { "About" } }
            }))
            .route(
                FsRoute::new("/submit")
                    .post(|_ctx| async { "submitted" })
                    .with_error_handler(|_ctx, err| async move {
                        let status = err.status();
                        let allow = err
                            .into_response()
                            .headers()
                            .get(header::ALLOW)
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_owned();
                        Response::builder()
                            .status(status)
                            .header(header::ALLOW, allow)
                            .body("scoped-405")
                    }),
            );

        let client = App::<()>::new().fs_routes(router).test_client();

        let get = client.get("/about").send().await;
        get.assert_status_is_ok();
        get.assert_text("<h1>About</h1>").await;

        let head = client.head("/about").send().await;
        head.assert_status_is_ok();
        head.assert_text("").await;

        let bad = client.delete("/submit").send().await;
        bad.assert_status(StatusCode::METHOD_NOT_ALLOWED);
        bad.assert_header(header::ALLOW, "POST");
        bad.assert_text("scoped-405").await;
    }

    // [spec:frosh:req:routing.optional-segments/test]
    #[tokio::test]
    async fn optional_segments_match_present_omitted_and_rank_specificity() {
        let router =
            FsRouter::<()>::default()
                .route(FsRoute::new("/:lang?").get(|ctx| async move {
                    format!("home:{}", ctx.param("lang").unwrap_or("none"))
                }))
                .route(FsRoute::new("/:lang?/about").get(|ctx| async move {
                    format!("about:{}", ctx.param("lang").unwrap_or("none"))
                }))
                .route(FsRoute::new("/:lang?/resource/:id").get(|ctx| async move {
                    format!(
                        "resource:{}:{}",
                        ctx.param("lang").unwrap_or("none"),
                        ctx.param("id").unwrap_or("")
                    )
                }))
                .route(FsRoute::new("/:lang?/doc/*slug").get(|ctx| async move {
                    format!(
                        "doc:{}:{}",
                        ctx.param("lang").unwrap_or("none"),
                        ctx.param("slug").unwrap_or("")
                    )
                }))
                .route(FsRoute::new("/api/search").get(|_ctx| async move { "api:search" }))
                .route(FsRoute::new("/blog/:slug").get(|ctx| async move {
                    format!("req-dyn:{}", ctx.param("slug").unwrap_or(""))
                }))
                .route(FsRoute::new("/blog/:slug?").get(|ctx| async move {
                    format!("opt-dyn:{}", ctx.param("slug").unwrap_or("none"))
                }));

        let client = App::<()>::new().fs_routes(router).test_client();

        client.get("/").send().await.assert_text("home:none").await;
        client.get("/se").send().await.assert_text("home:se").await;
        client
            .get("/about")
            .send()
            .await
            .assert_text("about:none")
            .await;
        client
            .get("/se/about")
            .send()
            .await
            .assert_text("about:se")
            .await;
        client
            .get("/resource/divvun-kbd")
            .send()
            .await
            .assert_text("resource:none:divvun-kbd")
            .await;
        client
            .get("/nb/resource/divvun-kbd")
            .send()
            .await
            .assert_text("resource:nb:divvun-kbd")
            .await;
        client
            .get("/doc/tts/mac")
            .send()
            .await
            .assert_text("doc:none:tts/mac")
            .await;
        client
            .get("/en/doc/tts/mac")
            .send()
            .await
            .assert_text("doc:en:tts/mac")
            .await;
        client
            .get("/api/search")
            .send()
            .await
            .assert_text("api:search")
            .await;
        client
            .get("/blog/post-1")
            .send()
            .await
            .assert_text("req-dyn:post-1")
            .await;
        client
            .get("/blog")
            .send()
            .await
            .assert_text("opt-dyn:none")
            .await;
        client
            .get("/en/doc/datamaskiner-snakker-s%C3%B8rsamisk")
            .send()
            .await
            .assert_text("doc:en:datamaskiner-snakker-sørsamisk")
            .await;
        client
            .get("/nb/resource/s%C3%A1mi-kbd")
            .send()
            .await
            .assert_text("resource:nb:sámi-kbd")
            .await;
    }
}
