use std::borrow::Cow;
use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;

use dioxus::prelude::Element;
use poem::endpoint::BoxEndpoint;
use poem::http::Method;
use poem::{Body, Endpoint, EndpointExt, Request, Response};

use crate::chain::{Next, RequestEnvelope};
use crate::context::{
    Context, ErrorHandler, FnErrorHandler, FnHandler, Handler, IntoRouteResult, PageRenderer,
    RouteResult,
};
use crate::dispatch::{PathOwner, RouteProbe};
use crate::error::{ErrorPages, HttpError, MethodNotAllowedError};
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
pub(crate) enum PatternSegment {
    Static(String),
    Dynamic(String),
    Optional(String),
    CatchAll(String),
}

// [spec:frosh:req:routing.optional-segments]
pub(crate) fn parse_pattern(pattern: &str) -> Vec<PatternSegment> {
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
pub(crate) fn compare_patterns(a: &[PatternSegment], b: &[PatternSegment]) -> std::cmp::Ordering {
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

    /// A boundary has none: it only gives unmatched URLs a middleware chain and
    /// an error handler.
    fn has_handlers(&self) -> bool {
        self.page_renderer.is_some() || !self.methods.is_empty()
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
    boundaries: Vec<Arc<FsRoute<S>>>,
}

impl<S> Default for FsRouter<S> {
    fn default() -> Self {
        Self {
            routes: Vec::new(),
            boundaries: Vec::new(),
        }
    }
}

impl<S: Clone + Send + Sync + 'static> FsRouter<S> {
    pub fn route(mut self, route: FsRoute<S>) -> Self {
        self.routes.push(Arc::new(route));
        self
    }

    pub(crate) fn merge(mut self, other: Self) -> Self {
        self.routes.extend(other.routes);
        self.boundaries.extend(other.boundaries);
        self
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.routes.is_empty() && !self.has_boundaries()
    }

    pub(crate) fn has_boundaries(&self) -> bool {
        !self.boundaries.is_empty()
    }

    pub(crate) fn without_boundaries(mut self) -> Self {
        self.boundaries.clear();
        self
    }

    /// Answers the URLs under `directory`'s pattern that match no route: its
    /// middleware runs, and its error handler receives a 404 error. The deepest
    /// matching directory wins.
    // [spec:frosh:req:routing.unmatched-errors]
    pub fn boundary(mut self, directory: FsRoute<S>) -> Self {
        self.boundaries.push(Arc::new(directory));
        self
    }

    pub(crate) fn into_router_endpoint(mut self) -> FsRouterEndpoint<S> {
        let boundaries = (!self.boundaries.is_empty()).then(|| {
            let directories = FsRouter {
                routes: std::mem::take(&mut self.boundaries),
                boundaries: Vec::new(),
            };
            Arc::new(directories.into_router_endpoint())
        });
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
            let error_pages = ErrorPages::new(None, route.error_handler.clone());
            let leaf = Arc::new(
                FsRouteLeaf {
                    route: Arc::clone(&route),
                }
                .boxed(),
            );
            compiled.push(CompiledFsRoute {
                route,
                middlewares,
                error_pages,
                leaf,
                min_segments,
                max_segments,
            });
        }

        FsRouterEndpoint {
            routes: Arc::from(compiled),
            static_routes,
            dynamic_routes,
            boundaries,
        }
    }
}

struct CompiledFsRoute<S> {
    route: Arc<FsRoute<S>>,
    middlewares: Arc<[SharedMiddleware<S>]>,
    error_pages: Option<Arc<ErrorPages<S>>>,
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
        let mut env = RequestEnvelope::<S>::take(&mut req)?;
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

        if !self.route.has_handlers() {
            return Err(poem::error::NotFoundError.into());
        }
        Err(MethodNotAllowedError::new(self.route.allowed_methods()).into())
    }
}

pub(crate) struct FsRouterEndpoint<S> {
    routes: Arc<[CompiledFsRoute<S>]>,
    static_routes: HashMap<String, usize>,
    dynamic_routes: Vec<usize>,
    boundaries: Option<Arc<FsRouterEndpoint<S>>>,
}

/// The index of a matched route and the parameters its pattern captured.
pub(crate) type RouteMatch = (usize, HashMap<String, String>);

impl<S: Clone + Send + Sync + 'static> FsRouterEndpoint<S> {
    // [spec:frosh:req:routing.path-matching]
    pub(crate) fn match_route(&self, path: &str) -> Option<RouteMatch> {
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

    /// The boundary of the deepest directory `path` lies in.
    // [spec:frosh:req:routing.unmatched-errors]
    pub(crate) fn match_boundary(&self, path: &str) -> Option<(&Arc<Self>, RouteMatch)> {
        let boundaries = self.boundaries.as_ref()?;
        // Trying every ancestor of the URL would let a long one take quadratic
        // time, so the search starts at the deepest directory there is.
        let deepest = boundaries
            .routes
            .iter()
            .map(|directory| directory.route.segments.len())
            .max()?;
        let segments: Vec<&str> = path
            .split('/')
            .filter(|segment| !segment.is_empty())
            .take(deepest)
            .collect();
        (0..=segments.len()).rev().find_map(|depth| {
            let matched = boundaries.match_route(&segments[..depth].join("/"))?;
            Some((boundaries, matched))
        })
    }

    /// How many static segments the matched pattern starts with. A boundary spells
    /// nothing out, whatever its pattern.
    pub(crate) fn static_prefix_len(&self, (route_idx, _): &RouteMatch) -> Option<usize> {
        let route = &self.routes[*route_idx].route;
        let is_static = |seg: &&PatternSegment| matches!(seg, PatternSegment::Static(_));
        route
            .has_handlers()
            .then(|| route.segments.iter().take_while(is_static).count())
    }

    // [spec:frosh:req:ssr.context-layouts]
    pub(crate) async fn serve(
        &self,
        mut req: Request,
        (route_idx, params): RouteMatch,
    ) -> RouteResult {
        let compiled = &self.routes[route_idx];
        let route = &compiled.route;
        if req.extensions().get::<RouteProbe>().is_some() {
            return if route.has_handlers() {
                Ok(PathOwner::Route.answer())
            } else {
                Err(poem::error::NotFoundError.into())
            };
        }
        if route.has_handlers() {
            RouteName::record(&req, route.pattern());
        }

        let RequestEnvelope {
            state,
            info,
            layouts,
            rsx_layouts,
        } = RequestEnvelope::<S>::take(&mut req)?;
        let merged_layouts = layouts.extend(&route.layouts);
        let merged_rsx_layouts = rsx_layouts.extend(&route.rsx_layouts);
        req.extensions_mut().insert(MatchedParams(Arc::new(params)));

        Next::new(
            Arc::clone(&compiled.middlewares),
            Arc::clone(&compiled.leaf),
            compiled.error_pages.clone(),
        )
        .run(req, state, info, merged_layouts, merged_rsx_layouts)
        .await
    }
}

impl<S: Clone + Send + Sync + 'static> Endpoint for FsRouterEndpoint<S> {
    type Output = Response;

    // [spec:frosh:sem:routing.specificity]
    async fn call(&self, req: Request) -> poem::Result<Self::Output> {
        let path = req.uri().path();
        if let Some(matched) = self.match_route(path) {
            return self.serve(req, matched).await;
        }
        match self.match_boundary(path) {
            Some((directories, matched)) => directories.serve(req, matched).await,
            None => Err(poem::error::NotFoundError.into()),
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
