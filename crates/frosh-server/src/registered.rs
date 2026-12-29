use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;

use poem::http::{Method, StatusCode, header};
use poem::{Body, Request, Response};

use crate::chain::RequestEnvelope;
use crate::context::{Context, FnHandler, Handler, IntoRouteResult, RouteResult};
use crate::either_slash::{EitherSlash, other_form};
use crate::fs_routes::MatchedParams;
use crate::request_path::segments;
use crate::route_name::RouteName;
use crate::route_pattern::{Precedence, RoutePattern};

pub(crate) struct MethodMap<S> {
    pub(crate) methods: HashMap<Method, Arc<dyn Handler<S>>>,
    pub(crate) all: Option<Arc<dyn Handler<S>>>,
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

pub(crate) struct RegisteredRoute<S> {
    pattern: RoutePattern,
    pub(crate) precedence: Precedence,
    methods: MethodMap<S>,
}

impl<S: Clone + Send + Sync + 'static> RegisteredRoute<S> {
    // [spec:frosh:req:app.method-routing]
    pub(crate) async fn call(
        &self,
        mut req: Request,
        params: HashMap<String, String>,
    ) -> RouteResult {
        RouteName::record(&req, &self.pattern.source);
        req.extensions_mut().insert(MatchedParams(Arc::new(params)));
        let RequestEnvelope {
            state,
            info,
            layouts,
            rsx_layouts,
        } = RequestEnvelope::<S>::take(&mut req)?;
        let method = req.method().clone();
        let context = Context::new_with_rsx(req, state, info, layouts, rsx_layouts);

        if let Some(handler) = self.methods.methods.get(&method) {
            return handler.call(context).await;
        }
        if method == Method::HEAD
            && let Some(get_handler) = self.methods.methods.get(&Method::GET)
        {
            let mut response = get_handler.call(context).await?;
            response.set_body(Body::empty());
            return Ok(response);
        }
        if let Some(handler) = &self.methods.all {
            return handler.call(context).await;
        }
        Ok(Response::builder()
            .status(StatusCode::METHOD_NOT_ALLOWED)
            .header(header::ALLOW, self.methods.allow_header())
            .finish())
    }
}

/// The routes registered with `App::get` and its like.
pub(crate) struct RouteTable<S> {
    routes: Vec<RegisteredRoute<S>>,
}

impl<S> Default for RouteTable<S> {
    fn default() -> Self {
        Self { routes: Vec::new() }
    }
}

impl<S> RouteTable<S> {
    /// The handlers of `pattern`, which joins the table if it is new.
    ///
    /// # Panics
    ///
    /// If `pattern` is malformed: the route could never answer.
    pub(crate) fn methods_mut(&mut self, pattern: &str) -> &mut MethodMap<S> {
        let pattern = RoutePattern::parse(pattern).unwrap_or_else(|problem| panic!("{problem}"));
        let known = |route: &RegisteredRoute<S>| route.pattern.source == pattern.source;
        let index = self.routes.iter().position(known).unwrap_or_else(|| {
            self.routes.push(RegisteredRoute {
                precedence: pattern.precedence(),
                pattern,
                methods: MethodMap::default(),
            });
            self.routes.len() - 1
        });
        &mut self.routes[index].methods
    }

    /// # Panics
    ///
    /// If the app has a route for it already: one of the two would never answer.
    pub(crate) fn add_file<F, Fut, R, M>(&mut self, path: &str, handler: F)
    where
        S: Send + Sync + 'static,
        F: Fn(Context<S>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: IntoRouteResult<M>,
        M: 'static,
    {
        let handler = Arc::new(FnHandler::new(handler));
        let earlier = self.methods_mut(path).methods.insert(Method::GET, handler);
        assert!(
            earlier.is_none(),
            "`{path}` has a route of its own as well as the one that Frosh adds: remove either"
        );
    }

    pub(crate) fn holds(&self, precedence: &Precedence) -> bool {
        self.routes
            .iter()
            .any(|route| route.precedence == *precedence)
    }

    pub(crate) fn sorted(mut self) -> Self {
        self.routes.sort_by(|a, b| a.precedence.cmp(&b.precedence));
        self
    }

    /// The route that answers a request for `path`, in a table that is
    /// [`sorted`](Self::sorted), and its parameters.
    // [spec:frosh:req:routing.path-matching+1]
    // [spec:frosh:req:app.trailing-slashes+2]
    pub(crate) fn find(
        &self,
        path: &str,
        either_slash: Option<EitherSlash>,
    ) -> Option<(&RegisteredRoute<S>, HashMap<String, String>)> {
        segments(path)?;
        let sent = self.first_match(path);
        let other_path = either_slash.and_then(|EitherSlash| other_form(path));
        let other = other_path.and_then(|path| self.first_match(&path));
        let found = match (sent, other) {
            (Some(sent), Some(other)) if other.rank() < sent.rank() => other,
            (sent, other) => sent.or(other)?,
        };
        Some((found.route, found.params))
    }

    fn first_match(&self, path: &str) -> Option<Match<'_, S>> {
        self.routes.iter().find_map(|route| {
            Some(Match {
                params: route.pattern.matches(path)?,
                has_slash: path.ends_with('/'),
                route,
            })
        })
    }
}

/// The route that one form of a path belongs to.
struct Match<'a, S> {
    route: &'a RegisteredRoute<S>,
    params: HashMap<String, String>,
    has_slash: bool,
}

impl<S> Match<'_, S> {
    /// The lower one of the two forms of a path wins. A slash that the pattern
    /// does not have has ended up in the parameter of a catch-all.
    fn rank(&self) -> (&[(u8, u8)], bool) {
        const SLASH: (u8, u8) = (0, b'/');
        let precedence = &self.route.precedence;
        let bare = precedence.strip_suffix(&[SLASH]);
        (bare.unwrap_or(precedence), self.has_slash != bare.is_some())
    }
}
