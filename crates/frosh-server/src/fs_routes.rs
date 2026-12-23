use std::borrow::Cow;
use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;

use dioxus::prelude::Element;
use poem::endpoint::BoxEndpoint;
use poem::http::{Method, StatusCode};
use poem::{Body, Endpoint, EndpointExt, Request, Response};

use crate::app::{RenderExtensionsSnap, RequestHeadSnap, RouteProbe};
use crate::context::{
    Context, ErrorHandler, ErrorStateSlot, FnErrorHandler, FnHandler, Handler, IntoRouteResult,
    Next, PageRenderer, RequestEnvelope,
};
use crate::error::{HttpError, MethodNotAllowedError};
use crate::info::ConnectionInfo;
use crate::layout::{LayoutChain, RouteConfig, RsxLayoutChain};
use crate::layout_export::LayoutExport;
use crate::middleware_list::{IntoMiddlewareStack, SharedMiddleware};
use crate::request_path;
use crate::route_name::RouteName;

#[derive(Clone, Debug, Default)]
pub(crate) struct MatchedParams(pub(crate) Arc<HashMap<String, String>>);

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
                PatternSegment::Static(request_path::normalized(part))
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

fn segment_bounds(pattern: &[PatternSegment]) -> (usize, Option<usize>) {
    let mut min = 0usize;
    let mut max = Some(0usize);
    for seg in pattern {
        match seg {
            PatternSegment::Static(_) | PatternSegment::Dynamic(_) => {
                min += 1;
                max = max.map(|m| m + 1);
            }
            PatternSegment::Optional(_) => {
                max = max.map(|m| m + 1);
            }
            PatternSegment::CatchAll(_) => {
                min += 1;
                max = None;
            }
        }
    }
    (min, max)
}

fn static_key_for_pattern(pattern: &[PatternSegment]) -> Option<String> {
    let mut key = String::new();
    for (idx, seg) in pattern.iter().enumerate() {
        match seg {
            PatternSegment::Static(lit) => {
                if idx > 0 {
                    key.push('/');
                }
                key.push_str(lit);
            }
            _ => return None,
        }
    }
    Some(key)
}

type RawParams<'a> = Vec<(&'a str, Cow<'a, str>)>;

// [spec:frosh:req:routing.optional-segments]
// [spec:frosh:req:routing.catch-all-suffix]
fn match_pattern_parts<'a>(
    pattern: &'a [PatternSegment],
    req_parts: &[&'a str],
) -> Option<(RawParams<'a>, MatchScore)> {
    fn recurse<'a>(
        pattern: &'a [PatternSegment],
        req_parts: &[&'a str],
        p_idx: usize,
        r_idx: usize,
        params: &mut RawParams<'a>,
        trace: &mut Vec<u8>,
        omitted: usize,
    ) -> Option<(RawParams<'a>, MatchScore)> {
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
                params.push((name.as_str(), request_path::decode_segment(val)));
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
                params.pop();
                res
            }
            PatternSegment::Optional(name) => {
                let mut best: Option<(RawParams<'a>, MatchScore)> = None;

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
                    params.push((name.as_str(), request_path::decode_segment(val)));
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
                    params.pop();
                }

                best
            }
            PatternSegment::CatchAll(name) => {
                let left = req_parts.len() - r_idx;
                let (fewest_after, most_after) = segment_bounds(&pattern[p_idx + 1..]);
                let longest = left.saturating_sub(fewest_after);
                let shortest = most_after.map_or(1, |most| left.saturating_sub(most).max(1));
                let trace_len = trace.len();
                trace.resize(trace_len + shortest - 1, 3);
                // The first match is the most specific one: each segment left to
                // the rest of the pattern ranks before one the catch-all takes.
                let matched = (shortest..=longest).find_map(|taken| {
                    trace.push(3);
                    let end = r_idx + taken;
                    let (mut found, score) =
                        recurse(pattern, req_parts, p_idx + 1, end, params, trace, omitted)?;
                    let bound = request_path::decode_rest(&req_parts[r_idx..end]);
                    found.push((name.as_str(), Cow::Owned(bound)));
                    Some((found, score))
                });
                trace.truncate(trace_len);
                matched
            }
        }
    }

    let mut params = Vec::new();
    let mut trace = Vec::with_capacity(req_parts.len());
    recurse(pattern, req_parts, 0, 0, &mut params, &mut trace, 0)
}

pub struct FsRoute<S = ()> {
    pattern: String,
    segments: Vec<PatternSegment>,
    config: RouteConfig,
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
            config: RouteConfig::default(),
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

    // [spec:frosh:req:routing.route-exports]
    pub fn with_config(mut self, config: RouteConfig) -> Self {
        self.config = config;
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

    // [spec:frosh:req:routing.route-exports]
    pub fn head<F, Fut, R, M>(self, handler: F) -> Self
    where
        F: Fn(Context<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: IntoRouteResult<M>,
        M: 'static,
    {
        self.method(Method::HEAD, handler)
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

    // [spec:frosh:req:routing.route-exports]
    pub fn patch<F, Fut, R, M>(self, handler: F) -> Self
    where
        F: Fn(Context<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: IntoRouteResult<M>,
        M: 'static,
    {
        self.method(Method::PATCH, handler)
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

    // [spec:frosh:req:ssr.context-layouts]
    pub fn with_app_wrapper_export<M>(mut self, wrapper: impl LayoutExport<S, M>) -> Self {
        wrapper.set_app_wrapper(&mut self.layouts, &mut self.rsx_layouts);
        self
    }

    // [spec:frosh:req:ssr.context-layouts]
    pub fn with_layout_export<M>(mut self, layout: impl LayoutExport<S, M>) -> Self {
        layout.push_layout(&mut self.layouts, &mut self.rsx_layouts);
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

    pub(crate) fn into_router_endpoint(
        mut self,
        initial_state: S,
        trust_proxy: bool,
        app_layouts: LayoutChain,
        app_rsx_layouts: RsxLayoutChain<S>,
    ) -> FsRouterEndpoint<S> {
        self.routes
            .sort_by(|a, b| compare_patterns(&a.segments, &b.segments));
        let mut static_routes = HashMap::new();
        let mut dynamic_routes = Vec::new();
        let mut compiled = Vec::with_capacity(self.routes.len());

        for route in self.routes {
            let idx = compiled.len();
            if let Some(key) = static_key_for_pattern(&route.segments) {
                static_routes.entry(key).or_insert(idx);
            } else {
                dynamic_routes.push(idx);
            }
            let (min_segments, max_segments) = segment_bounds(&route.segments);
            let middlewares = Arc::from(route.middlewares.clone());
            let leaf = Arc::new(
                FsRouteLeaf {
                    route: Arc::clone(&route),
                }
                .boxed(),
            );
            compiled.push(CompiledFsRoute {
                route,
                middlewares,
                leaf,
                min_segments,
                max_segments,
            });
        }

        FsRouterEndpoint {
            routes: Arc::from(compiled),
            static_routes,
            dynamic_routes,
            initial_state,
            trust_proxy,
            app_layouts,
            app_rsx_layouts,
        }
    }
}

struct CompiledFsRoute<S> {
    route: Arc<FsRoute<S>>,
    middlewares: Arc<[SharedMiddleware<S>]>,
    leaf: Arc<BoxEndpoint<'static>>,
    min_segments: usize,
    max_segments: Option<usize>,
}

struct FsRouteLeaf<S> {
    route: Arc<FsRoute<S>>,
}

impl<S: Clone + Send + Sync + 'static> Endpoint for FsRouteLeaf<S> {
    type Output = Response;

    // [spec:frosh:req:routing.auto-get-and-methods]
    // [spec:frosh:req:ssr.context-layouts]
    async fn call(&self, mut req: Request) -> poem::Result<Self::Output> {
        let mut env = req
            .extensions_mut()
            .remove::<RequestEnvelope<S>>()
            .ok_or_else(|| poem::Error::from_status(StatusCode::INTERNAL_SERVER_ERROR))?;
        env.layouts = env.layouts.opting_out(&self.route.config);
        env.rsx_layouts = env.rsx_layouts.opting_out(&self.route.config);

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

pub(crate) struct FsRouterEndpoint<S> {
    routes: Arc<[CompiledFsRoute<S>]>,
    static_routes: HashMap<String, usize>,
    dynamic_routes: Vec<usize>,
    initial_state: S,
    trust_proxy: bool,
    app_layouts: LayoutChain,
    app_rsx_layouts: RsxLayoutChain<S>,
}

impl<S> FsRouterEndpoint<S> {
    // [spec:frosh:req:routing.path-matching]
    fn match_route(&self, path: &str) -> Option<(usize, HashMap<String, String>)> {
        let req_parts = request_path::segments(path)?;
        if let Some(&idx) = self.static_routes.get(path.trim_matches('/')) {
            return Some((idx, HashMap::new()));
        }

        let seg_count = req_parts.len();
        let mut best: Option<(usize, RawParams<'_>, MatchScore)> = None;
        for &idx in &self.dynamic_routes {
            let compiled = &self.routes[idx];
            if seg_count < compiled.min_segments {
                continue;
            }
            if compiled.max_segments.is_some_and(|max| seg_count > max) {
                continue;
            }
            if let Some((raw_params, score)) =
                match_pattern_parts(&compiled.route.segments, &req_parts)
            {
                let replace = match &best {
                    None => true,
                    Some((_, _, best_score)) => score < *best_score,
                };
                if replace {
                    best = Some((idx, raw_params, score));
                }
            }
        }

        best.map(|(idx, raw_params, _)| {
            let mut params = HashMap::with_capacity(raw_params.len());
            for (k, v) in raw_params {
                params.insert(k.to_owned(), v.into_owned());
            }
            (idx, params)
        })
    }

    pub(crate) fn matches_path(&self, path: &str) -> bool {
        self.match_route(path).is_some()
    }
}

impl<S: Clone + Send + Sync + 'static> Endpoint for FsRouterEndpoint<S> {
    type Output = Response;

    // [spec:frosh:sem:routing.specificity]
    // [spec:frosh:req:ssr.context-layouts]
    async fn call(&self, mut req: Request) -> poem::Result<Self::Output> {
        let Some((route_idx, params)) = self.match_route(req.uri().path()) else {
            return Err(poem::error::NotFoundError.into());
        };
        if req.extensions().get::<RouteProbe>().is_some() {
            return Ok(Response::default());
        }
        let compiled = &self.routes[route_idx];
        let route = &compiled.route;
        RouteName::record(&req, route.pattern());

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
        req.extensions_mut().insert(MatchedParams(Arc::new(params)));

        let error_snap = if route.error_handler.is_some() {
            let slot = req
                .extensions()
                .get::<ErrorStateSlot<S>>()
                .cloned()
                .unwrap_or_else(|| {
                    let slot = ErrorStateSlot(Arc::new(std::sync::Mutex::new(None)));
                    req.extensions_mut().insert(slot.clone());
                    slot
                });
            Some((
                slot,
                RequestHeadSnap::capture(&req),
                RenderExtensionsSnap::capture(&req),
                state.clone(),
                info.clone(),
                merged_layouts.clone(),
                merged_rsx_layouts.clone(),
            ))
        } else {
            None
        };

        let next = Next::new(
            Arc::clone(&compiled.middlewares),
            Arc::clone(&compiled.leaf),
        );
        match next
            .run(req, state, info, merged_layouts, merged_rsx_layouts)
            .await
        {
            Ok(resp) => Ok(resp),
            Err(err) => {
                if let (
                    Some(eh),
                    Some((
                        state_slot,
                        head_snap,
                        ext_snap,
                        fallback_state,
                        fallback_info,
                        fallback_layouts,
                        fallback_rsx_layouts,
                    )),
                ) = (&route.error_handler, error_snap)
                {
                    let mut err_req = head_snap.into_request();
                    ext_snap.apply_to(&mut err_req);
                    let latest_state = state_slot.latest().unwrap_or(fallback_state);
                    let ctx = Context::new_with_rsx(
                        err_req,
                        latest_state,
                        fallback_info,
                        fallback_layouts,
                        fallback_rsx_layouts,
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

    use super::{match_pattern_parts, parse_pattern};

    use dioxus::prelude::*;
    use poem::Response;
    use poem::http::{StatusCode, header};

    use crate::{
        App, Context, FromParams, FsRoute, FsRouter, HttpError, RouteConfig, middleware_fn,
    };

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

    // [spec:frosh:req:ssr.context-layouts/test]
    #[tokio::test]
    async fn layout_exports_take_html_or_rsx() -> Result<(), String> {
        struct Report {
            body: String,
        }

        fn html(inner: String) -> String {
            format!("<html-layout>{inner}</html-layout>")
        }

        fn rsx_layout<S: 'static>(_ctx: &Context<S>, children: Element) -> Element {
            rsx! { main { {children} } }
        }

        fn rsx_app(_ctx: &Context, children: Element) -> Element {
            rsx! { section { {children} } }
        }

        async fn produce() -> Report {
            let route = FsRoute::page("/", |_ctx| async {
                rsx! { "page" }
            })
            .with_app_wrapper_export(rsx_app)
            .with_layout_export(rsx_layout)
            .with_app_wrapper_export(|inner: String| format!("<html-app>{inner}</html-app>"))
            .with_layout_export(html);
            let client = App::<()>::new()
                .fs_routes(FsRouter::default().route(route))
                .test_client();
            let page = client.get("/").send().await;
            Report {
                body: page.0.into_body().into_string().await.unwrap_or_default(),
            }
        }

        fn assert_report(Report { body }: Report) -> Result<(), String> {
            let page = "<section><main>page</main></section>";
            if !body.contains(&html(page.to_owned())) || !body.contains("<html-app>") {
                return Err(format!("expected both shapes of wrapper: {body}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:routing.route-exports/test]
    #[tokio::test]
    async fn head_patch_and_config_reach_a_route() -> Result<(), String> {
        struct Report {
            head: Option<String>,
            patches: [String; 2],
            allow: Option<String>,
            bare: String,
            unwrapped: String,
        }

        async fn produce() -> Report {
            let route = |config| {
                FsRoute::new("/post")
                    .with_config(config)
                    .with_layout(|inner| format!("<layout>{inner}</layout>"))
                    .with_rsx_app_wrapper(|_ctx, children| rsx! { section { {children} } })
                    .get(|ctx| async move { ctx.render(rsx! { "post" }) })
                    .head(|_ctx| async { Response::builder().header("x-handler", "head").finish() })
                    .patch(|_ctx| async { "patched" })
            };
            let app = |config| {
                App::<()>::new()
                    .layout(|inner| format!("<outer>{inner}</outer>"))
                    .patch("/registered", |_ctx| async { "patched" })
                    .fs_routes(FsRouter::default().route(route(config)))
                    .test_client()
            };
            let bare = app(RouteConfig {
                skip_app_wrapper: true,
                skip_inherited_layouts: true,
            });
            let unwrapped = app(RouteConfig {
                skip_app_wrapper: true,
                ..RouteConfig::default()
            });
            let text = async |request: poem::test::TestRequestBuilder<'_, _>| {
                let answer = request.send().await.0;
                answer.into_body().into_string().await.unwrap_or_default()
            };
            let head = bare.head("/post").send().await.0;
            let refused = bare.delete("/post").send().await.0;
            Report {
                head: head.header("x-handler").map(ToOwned::to_owned),
                patches: [
                    text(bare.patch("/post")).await,
                    text(bare.patch("/registered")).await,
                ],
                allow: refused.header(header::ALLOW).map(ToOwned::to_owned),
                bare: text(bare.get("/post")).await,
                unwrapped: text(unwrapped.get("/post")).await,
            }
        }

        fn assert_report(
            Report {
                head,
                patches,
                allow,
                bare,
                unwrapped,
            }: Report,
        ) -> Result<(), String> {
            if head.as_deref() != Some("head") || patches != ["patched", "patched"] {
                return Err(format!("a handler was not called: {head:?} {patches:?}"));
            }
            if allow.as_deref() != Some("GET, HEAD, PATCH") {
                return Err(format!("expected every method to be listed: {allow:?}"));
            }
            if bare.contains("<layout>") || bare.contains("<outer>") || bare.contains("<section>") {
                return Err(format!("the route opted out of every wrapper: {bare}"));
            }
            if !unwrapped.contains("<outer><layout>post</layout></outer>") {
                return Err(format!(
                    "only the app wrapper was opted out of: {unwrapped}"
                ));
            }
            Ok(())
        }

        assert_report(produce().await)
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

    // [spec:frosh:req:routing.catch-all-suffix/test]
    #[test]
    fn a_catch_all_takes_the_fewest_segments() -> Result<(), String> {
        struct Report {
            bound: Vec<Option<Vec<String>>>,
        }

        fn produce() -> Report {
            let matched = |pattern, path: &str| {
                let pattern = parse_pattern(pattern);
                let segments: Vec<&str> = path.split('/').collect();
                let (params, _) = match_pattern_parts(&pattern, &segments)?;
                let bind = |(name, value)| format!("{name}={value}");
                Some(params.into_iter().map(bind).collect())
            };
            Report {
                bound: vec![
                    matched("/*a", "x/y"),
                    matched("/*a/end", "x/y/end"),
                    matched("/*a/end", "x/y"),
                    matched("/*a/end", "end"),
                    matched("/*a/:b?", "x/y/z"),
                    matched("/*a/mid/*b", "x/mid/y/mid/z"),
                    matched("/*a/mid/*b", "x/y/mid"),
                ],
            }
        }

        fn assert_report(Report { bound }: Report) -> Result<(), String> {
            let expected: Vec<Option<Vec<String>>> = [
                Some(&["a=x/y"][..]),
                Some(&["a=x/y"]),
                None,
                None,
                Some(&["b=z", "a=x/y"]),
                Some(&["b=y/mid/z", "a=x"]),
                None,
            ]
            .map(|params| Some(params?.iter().map(ToString::to_string).collect()))
            .into();
            if bound != expected {
                return Err(format!("expected {expected:?}, got {bound:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:routing.catch-all-suffix/test]
    #[tokio::test]
    async fn segments_after_a_catch_all_match() -> Result<(), String> {
        struct Report {
            answers: Vec<(&'static str, String)>,
        }

        async fn produce() -> Report {
            let patterns = [
                "/docs/*path",
                "/docs/*path/edit",
                "/docs/*path/history/:revision",
                "/wiki/*page/edit",
                "/files/*path/raw/:name?",
                "/diff/*from/to/*into",
            ];
            let router = patterns
                .into_iter()
                .fold(FsRouter::default(), |router, pattern| {
                    router.route(FsRoute::new(pattern).get(move |ctx| async move {
                        let named = |name| ctx.param(name).unwrap_or("-").to_owned();
                        let names = ["path", "page", "revision", "name", "from", "into"];
                        format!("{pattern} {}", names.map(named).join(" "))
                    }))
                });
            let client = App::<()>::new().fs_routes(router).test_client();
            let mut answers = Vec::new();
            for path in [
                "/docs/a/b",
                "/docs/a/b/edit",
                "/docs/edit",
                "/docs/edit/edit",
                "/docs/a/history/7",
                "/wiki/a/b",
                "/wiki/edit",
                "/files/a/raw",
                "/files/a/raw/b",
                "/diff/a/to/b/to/c",
            ] {
                let answer = client.get(path).send().await.0;
                answers.push((path, answer.into_body().into_string().await.unwrap()));
            }
            Report { answers }
        }

        fn assert_report(Report { answers }: Report) -> Result<(), String> {
            let expected = [
                "/docs/*path a/b - - - - -",
                "/docs/*path/edit a/b - - - - -",
                "/docs/*path edit - - - - -",
                "/docs/*path/edit edit - - - - -",
                "/docs/*path/history/:revision a - 7 - - -",
                "not found",
                "not found",
                "/files/*path/raw/:name? a - - - - -",
                "/files/*path/raw/:name? a - - b - -",
                "/diff/*from/to/*into - - - - a b/to/c",
            ];
            for ((path, body), expected) in answers.iter().zip(expected) {
                if body != expected {
                    return Err(format!("{path}: expected {expected:?}, got {body:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    #[tokio::test]
    async fn fallback_preserves_streaming_bodies_for_disjoint_routes() {
        let router = FsRouter::<()>::default().route(FsRoute::new("/fs-upload").post(
            |mut ctx| async move {
                let bytes = ctx.req_mut().take_body().into_string().await.unwrap();
                format!("fs:{bytes}")
            },
        ));

        let client = App::<()>::new()
            .post("/manual-upload", |mut ctx| async move {
                let bytes = ctx.req_mut().take_body().into_string().await.unwrap();
                format!("manual:{bytes}")
            })
            .fs_routes(router)
            .test_client();

        client
            .post("/fs-upload")
            .body("chunk-a")
            .send()
            .await
            .assert_text("fs:chunk-a")
            .await;
        client
            .post("/manual-upload")
            .body("chunk-b")
            .send()
            .await
            .assert_text("manual:chunk-b")
            .await;
        client
            .post("/missing")
            .body("ignored")
            .send()
            .await
            .assert_status(StatusCode::NOT_FOUND);
    }
}
