use std::sync::{Arc, Mutex};

use poem::http::{HeaderName, Method};
use poem::middleware::{Cors, Middleware as PoemMiddleware};
use poem::{Endpoint, Request, Response};

use crate::context::{BoxFuture, Context, Middleware, Next, RouteResult};
use crate::info::ConnectionInfo;
use crate::layout::{LayoutChain, RsxLayoutChain};

#[derive(Clone, Debug, Default)]
pub struct CorsConfig {
    origins: Vec<String>,
    allow_headers: Vec<String>,
    allow_methods: Vec<Method>,
    expose_headers: Vec<String>,
    max_age: Option<i32>,
    credentials: bool,
}

impl CorsConfig {
    pub fn allow_origin(mut self, origin: impl Into<String>) -> Self {
        self.origins.push(origin.into());
        self
    }

    pub fn allow_methods<I: IntoIterator<Item = Method>>(mut self, methods: I) -> Self {
        self.allow_methods.extend(methods);
        self
    }

    pub fn allow_headers<I, H>(mut self, headers: I) -> Self
    where
        I: IntoIterator<Item = H>,
        H: Into<String>,
    {
        self.allow_headers
            .extend(headers.into_iter().map(Into::into));
        self
    }

    pub fn expose_headers<I, H>(mut self, headers: I) -> Self
    where
        I: IntoIterator<Item = H>,
        H: Into<String>,
    {
        self.expose_headers
            .extend(headers.into_iter().map(Into::into));
        self
    }

    pub fn max_age(mut self, secs: i32) -> Self {
        self.max_age = Some(secs);
        self
    }

    pub fn allow_credentials(mut self, allow: bool) -> Self {
        self.credentials = allow;
        self
    }

    fn to_poem_cors(&self) -> Cors {
        let mut cors = Cors::new();
        for origin in &self.origins {
            cors = cors.allow_origin(origin);
        }
        if !self.allow_methods.is_empty() {
            cors = cors.allow_methods(self.allow_methods.clone());
        }
        if !self.allow_headers.is_empty() {
            let parsed: Vec<HeaderName> = self
                .allow_headers
                .iter()
                .filter_map(|h| HeaderName::from_bytes(h.as_bytes()).ok())
                .collect();
            cors = cors.allow_headers(parsed);
        }
        if !self.expose_headers.is_empty() {
            let parsed: Vec<HeaderName> = self
                .expose_headers
                .iter()
                .filter_map(|h| HeaderName::from_bytes(h.as_bytes()).ok())
                .collect();
            cors = cors.expose_headers(parsed);
        }
        if let Some(secs) = self.max_age {
            cors = cors.max_age(secs);
        }
        if self.credentials {
            cors = cors.allow_credentials(true);
        }
        cors
    }
}

type NextSlot<S> = (
    S,
    ConnectionInfo,
    LayoutChain,
    RsxLayoutChain<S>,
    Option<Next<S>>,
);

struct OnceNext<S> {
    slot: Mutex<Option<NextSlot<S>>>,
}

impl<S: Clone + Send + Sync + 'static> Endpoint for OnceNext<S> {
    type Output = Response;

    async fn call(&self, req: Request) -> poem::Result<Self::Output> {
        let (state, info, layouts, rsx_layouts, next) = self
            .slot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .ok_or_else(|| {
                poem::Error::from_status(poem::http::StatusCode::INTERNAL_SERVER_ERROR)
            })?;
        let ctx = match next {
            Some(n) => Context::with_next_rsx(req, state, info, layouts, rsx_layouts, n),
            None => Context::new_with_rsx(req, state, info, layouts, rsx_layouts),
        };
        ctx.next().await
    }
}

pub struct CorsMiddleware {
    poem_cors: Arc<Cors>,
}

impl<S: Clone + Send + Sync + 'static> Middleware<S> for CorsMiddleware {
    fn call(&self, ctx: Context<S>) -> BoxFuture<'static, RouteResult> {
        let poem_cors = Arc::clone(&self.poem_cors);
        Box::pin(async move {
            let (req, state, info, layouts, rsx_layouts, next) = ctx.into_parts();
            let ep = OnceNext {
                slot: Mutex::new(Some((state, info, layouts, rsx_layouts, next))),
            };
            poem_cors.as_ref().transform(ep).call(req).await
        })
    }
}

// [spec:frosh:req:security.cors]
pub fn cors(config: CorsConfig) -> CorsMiddleware {
    CorsMiddleware {
        poem_cors: Arc::new(config.to_poem_cors()),
    }
}
