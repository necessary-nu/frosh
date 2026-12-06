use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;

use poem::endpoint::BoxEndpoint;
use poem::http::{Method, StatusCode, header};
use poem::listener::TcpListener;
use poem::test::TestClient;
use poem::{Body, Endpoint, EndpointExt, Request, Response, Route, Server};

use crate::context::{
    Context, FnHandler, FnMiddleware, Handler, IntoRouteResult, Middleware, Next,
};

struct MethodMap<S> {
    methods: HashMap<Method, Arc<dyn Handler<S>>>,
    all: Option<Arc<dyn Handler<S>>>,
}

impl<S> Default for MethodMap<S> {
    fn default() -> Self {
        Self {
            methods: HashMap::new(),
            all: None,
        }
    }
}

impl<S> MethodMap<S> {
    fn allow_header(&self) -> String {
        const ORDER: [Method; 6] = [
            Method::GET,
            Method::HEAD,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
        ];

        let mut allowed: Vec<&str> = Vec::new();
        for method in &ORDER {
            if self.methods.contains_key(method)
                || (*method == Method::HEAD && self.methods.contains_key(&Method::GET))
            {
                allowed.push(method.as_str());
            }
        }
        for method in self.methods.keys() {
            if !ORDER.contains(method) {
                allowed.push(method.as_str());
            }
        }
        allowed.join(", ")
    }
}

struct PathEndpoint<S> {
    map: Arc<MethodMap<S>>,
    initial_state: S,
}

impl<S: Clone + Send + Sync + 'static> Endpoint for PathEndpoint<S> {
    type Output = Response;

    // [spec:frosh:req:app.method-routing]
    async fn call(&self, mut req: Request) -> poem::Result<Self::Output> {
        let state = req
            .extensions_mut()
            .remove::<S>()
            .unwrap_or_else(|| self.initial_state.clone());

        let method = req.method().clone();
        if let Some(handler) = self.map.methods.get(&method) {
            let ctx = Context::new(req, state);
            return handler.call(ctx).await;
        }

        if method == Method::HEAD
            && let Some(get_handler) = self.map.methods.get(&Method::GET)
        {
            let ctx = Context::new(req, state);
            let mut resp = get_handler.call(ctx).await?;
            resp.set_body(Body::empty());
            return Ok(resp);
        }

        if let Some(all_handler) = &self.map.all {
            let ctx = Context::new(req, state);
            return all_handler.call(ctx).await;
        }

        Ok(Response::builder()
            .status(StatusCode::METHOD_NOT_ALLOWED)
            .header(header::ALLOW, self.map.allow_header())
            .finish())
    }
}

struct AppEndpoint<S> {
    middlewares: Arc<[Arc<dyn Middleware<S>>]>,
    terminal: Arc<BoxEndpoint<'static>>,
    initial_state: S,
}

impl<S: Clone + Send + Sync + 'static> Endpoint for AppEndpoint<S> {
    type Output = Response;

    async fn call(&self, req: Request) -> poem::Result<Self::Output> {
        let next = Next::new(Arc::clone(&self.middlewares), Arc::clone(&self.terminal));
        next.run(req, self.initial_state.clone()).await
    }
}

// [spec:frosh:def:app.builder]
pub struct App<S = ()> {
    state: S,
    routes: Vec<(String, MethodMap<S>)>,
    route_index: HashMap<String, usize>,
    middlewares: Vec<Arc<dyn Middleware<S>>>,
}

impl<S: Default + Clone + Send + Sync + 'static> Default for App<S> {
    fn default() -> Self {
        Self::new()
    }
}

impl<S: Default + Clone + Send + Sync + 'static> App<S> {
    pub fn new() -> Self {
        Self::with_state(S::default())
    }
}

impl<S: Clone + Send + Sync + 'static> App<S> {
    pub fn with_state(state: S) -> Self {
        Self {
            state,
            routes: Vec::new(),
            route_index: HashMap::new(),
            middlewares: Vec::new(),
        }
    }

    fn method_map_mut(&mut self, path: &str) -> &mut MethodMap<S> {
        if let Some(&idx) = self.route_index.get(path) {
            &mut self.routes[idx].1
        } else {
            let idx = self.routes.len();
            self.route_index.insert(path.to_owned(), idx);
            self.routes.push((path.to_owned(), MethodMap::default()));
            &mut self.routes[idx].1
        }
    }

    fn register_method<F, Fut, R, M>(mut self, method: Method, path: &str, handler: F) -> Self
    where
        F: Fn(Context<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: IntoRouteResult<M>,
        M: 'static,
    {
        self.method_map_mut(path)
            .methods
            .insert(method, Arc::new(FnHandler::new(handler)));
        self
    }

    // [spec:frosh:req:app.method-routing]
    pub fn get<F, Fut, R, M>(self, path: &str, handler: F) -> Self
    where
        F: Fn(Context<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: IntoRouteResult<M>,
        M: 'static,
    {
        self.register_method(Method::GET, path, handler)
    }

    pub fn post<F, Fut, R, M>(self, path: &str, handler: F) -> Self
    where
        F: Fn(Context<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: IntoRouteResult<M>,
        M: 'static,
    {
        self.register_method(Method::POST, path, handler)
    }

    pub fn put<F, Fut, R, M>(self, path: &str, handler: F) -> Self
    where
        F: Fn(Context<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: IntoRouteResult<M>,
        M: 'static,
    {
        self.register_method(Method::PUT, path, handler)
    }

    pub fn delete<F, Fut, R, M>(self, path: &str, handler: F) -> Self
    where
        F: Fn(Context<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: IntoRouteResult<M>,
        M: 'static,
    {
        self.register_method(Method::DELETE, path, handler)
    }

    pub fn head<F, Fut, R, M>(self, path: &str, handler: F) -> Self
    where
        F: Fn(Context<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: IntoRouteResult<M>,
        M: 'static,
    {
        self.register_method(Method::HEAD, path, handler)
    }

    pub fn all<F, Fut, R, M>(mut self, path: &str, handler: F) -> Self
    where
        F: Fn(Context<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: IntoRouteResult<M>,
        M: 'static,
    {
        self.method_map_mut(path).all = Some(Arc::new(FnHandler::new(handler)));
        self
    }

    // [spec:frosh:req:app.middleware-chain]
    pub fn use_middleware<F, Fut, R, M>(mut self, middleware: F) -> Self
    where
        F: Fn(Context<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: IntoRouteResult<M>,
        M: 'static,
    {
        self.middlewares
            .push(Arc::new(FnMiddleware::new(middleware)));
        self
    }

    pub fn into_endpoint(self) -> BoxEndpoint<'static> {
        let mut router = Route::new();
        for (path, map) in self.routes {
            let ep = PathEndpoint {
                map: Arc::new(map),
                initial_state: self.state.clone(),
            };
            router = router.at(path, ep);
        }

        AppEndpoint {
            middlewares: Arc::from(self.middlewares),
            terminal: Arc::new(router.boxed()),
            initial_state: self.state,
        }
        .boxed()
    }

    pub fn test_client(self) -> TestClient<BoxEndpoint<'static>> {
        TestClient::new(self.into_endpoint())
    }

    pub async fn listen(self, addr: &str) -> std::io::Result<()> {
        Server::new(TcpListener::bind(addr))
            .run(self.into_endpoint())
            .await
    }
}
