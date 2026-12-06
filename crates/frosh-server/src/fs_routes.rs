use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;

use dioxus::prelude::Element;
use poem::http::{Method, StatusCode};
use poem::{Body, Endpoint, EndpointExt, Request, Response};

use crate::context::{
    Context, ErrorHandler, FnErrorHandler, FnHandler, Handler, IntoRouteResult, Next,
    RequestEnvelope,
};
use crate::error::{HttpError, MethodNotAllowedError};
use crate::info::ConnectionInfo;
use crate::layout::LayoutChain;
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
    CatchAll(String),
}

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
        PatternSegment::CatchAll(_) => 2,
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

fn match_pattern(pattern: &[PatternSegment], path: &str) -> Option<HashMap<String, String>> {
    let trimmed = path.trim_matches('/');
    let req_parts: Vec<&str> = if trimmed.is_empty() {
        Vec::new()
    } else {
        trimmed.split('/').collect()
    };

    let mut params = HashMap::new();
    let mut i = 0;
    while i < pattern.len() {
        match &pattern[i] {
            PatternSegment::CatchAll(name) => {
                if i >= req_parts.len() {
                    return None;
                }
                params.insert(name.clone(), req_parts[i..].join("/"));
                return Some(params);
            }
            PatternSegment::Dynamic(name) => {
                let val = *req_parts.get(i)?;
                params.insert(name.clone(), val.to_owned());
            }
            PatternSegment::Static(expected) => {
                let actual = *req_parts.get(i)?;
                if actual != expected {
                    return None;
                }
            }
        }
        i += 1;
    }

    if req_parts.len() == pattern.len() {
        Some(params)
    } else {
        None
    }
}

pub struct FsRoute<S = ()> {
    pattern: String,
    segments: Vec<PatternSegment>,
    methods: HashMap<Method, Arc<dyn Handler<S>>>,
    middlewares: Vec<SharedMiddleware<S>>,
    layouts: LayoutChain,
    error_handler: Option<Arc<dyn ErrorHandler<S>>>,
}

impl<S: Clone + Send + Sync + 'static> FsRoute<S> {
    pub fn new(pattern: &str) -> Self {
        Self {
            pattern: pattern.to_owned(),
            segments: parse_pattern(pattern),
            methods: HashMap::new(),
            middlewares: Vec::new(),
            layouts: LayoutChain::default(),
            error_handler: None,
        }
    }

    // [spec:frosh:req:routing.auto-get-and-methods]
    pub fn page<F, Fut>(pattern: &str, page_fn: F) -> Self
    where
        F: Fn(Context<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Element> + Send + 'static,
    {
        let page_fn = Arc::new(page_fn);
        Self::new(pattern).get(move |ctx: Context<S>| {
            let page_fn = Arc::clone(&page_fn);
            async move {
                let layouts = ctx.layouts().clone();
                let is_partial = ctx.is_partial();
                let manifest = ctx
                    .req()
                    .extensions()
                    .get::<crate::AssetManifest>()
                    .cloned()
                    .unwrap_or_default();
                let mut opts =
                    crate::ssr::RenderOptions::default().current_path(ctx.url().path().to_owned());
                opts.csp_nonce = ctx.csp_nonce().map(ToOwned::to_owned);
                opts.client_boot = ctx
                    .req()
                    .extensions()
                    .get::<crate::ClientBootConfig>()
                    .cloned();
                let el = page_fn(ctx).await;
                if is_partial {
                    crate::ssr::render_partial_response(el, &layouts, &manifest, opts)
                } else {
                    crate::ssr::render_page_with_assets(el, &layouts, &manifest, opts)
                }
            }
        })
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
        for m in &ORDER {
            if self.methods.contains_key(m)
                || (*m == Method::HEAD && self.methods.contains_key(&Method::GET))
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
    ) -> poem::endpoint::BoxEndpoint<'static> {
        self.routes
            .sort_by(|a, b| compare_patterns(&a.segments, &b.segments));
        FsRouterEndpoint {
            routes: Arc::from(self.routes),
            initial_state,
            trust_proxy,
            app_layouts,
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
    async fn call(&self, mut req: Request) -> poem::Result<Self::Output> {
        let env = req
            .extensions_mut()
            .remove::<RequestEnvelope<S>>()
            .ok_or_else(|| poem::Error::from_status(StatusCode::INTERNAL_SERVER_ERROR))?;

        let method = req.method().clone();
        if let Some(handler) = self.route.methods.get(&method) {
            let ctx = Context::new(req, env.state, env.info, env.layouts);
            return handler.call(ctx).await;
        }
        if method == Method::HEAD
            && let Some(get_handler) = self.route.methods.get(&Method::GET)
        {
            let ctx = Context::new(req, env.state, env.info, env.layouts);
            let mut resp = get_handler.call(ctx).await?;
            resp.set_body(Body::empty());
            return Ok(resp);
        }

        Err(MethodNotAllowedError::new(self.route.allowed_methods()).into())
    }
}

struct FsRouterEndpoint<S> {
    routes: Arc<[Arc<FsRoute<S>>]>,
    initial_state: S,
    trust_proxy: bool,
    app_layouts: LayoutChain,
}

impl<S: Clone + Send + Sync + 'static> Endpoint for FsRouterEndpoint<S> {
    type Output = Response;

    // [spec:frosh:sem:routing.specificity]
    async fn call(&self, mut req: Request) -> poem::Result<Self::Output> {
        let path = req.uri().path().to_owned();
        let matched = self.routes.iter().find_map(|route| {
            match_pattern(&route.segments, &path).map(|params| (Arc::clone(route), params))
        });

        let Some((route, params)) = matched else {
            return Err(poem::error::NotFoundError.into());
        };

        let (state, info, inherited_layouts) =
            if let Some(env) = req.extensions_mut().remove::<RequestEnvelope<S>>() {
                (env.state, env.info, env.layouts)
            } else {
                let info = ConnectionInfo::from_request(&req, self.trust_proxy);
                (self.initial_state.clone(), info, self.app_layouts.clone())
            };

        let merged_layouts = inherited_layouts.extend(&route.layouts);
        req.extensions_mut().insert(MatchedParams(params));

        let fallback_req = if route.error_handler.is_some() {
            Some(crate::app::clone_request_head(&req))
        } else {
            None
        };

        let leaf = FsRouteLeaf {
            route: Arc::clone(&route),
        };
        let next = Next::new(Arc::from(route.middlewares.clone()), Arc::new(leaf.boxed()));
        match next
            .run(req, state.clone(), info.clone(), merged_layouts.clone())
            .await
        {
            Ok(resp) => Ok(resp),
            Err(err) => {
                if let Some(eh) = &route.error_handler {
                    let err_req = fallback_req.expect("captured when error_handler is set");
                    let ctx = Context::new(err_req, state, info, merged_layouts);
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
}
