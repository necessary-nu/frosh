use std::sync::{Arc, Mutex};

use poem::endpoint::BoxEndpoint;
use poem::http::StatusCode;
use poem::{Endpoint, Request};

use crate::context::{Context, IntoRouteResult, Middleware, PlainResponse, RouteResult};
use crate::error::{ErrorPages, FailedRequest};
use crate::info::ConnectionInfo;
use crate::layout::{LayoutChain, RsxLayoutChain};

/// The latest state a request's middleware has passed on, for its error pages.
#[derive(Clone)]
pub(crate) struct ErrorStateSlot<S>(Arc<Mutex<S>>);

impl<S: Clone + Send + Sync + 'static> ErrorStateSlot<S> {
    /// The slot `req` carries, or a new one that starts at `state`.
    pub(crate) fn open(req: &mut Request, state: &S) -> Self {
        req.extensions_mut()
            .get_or_insert_with(|| Self(Arc::new(Mutex::new(state.clone()))))
            .clone()
    }

    pub(crate) fn update(&self, state: S) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = state;
    }

    pub(crate) fn latest(&self) -> S {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

#[derive(Clone)]
pub(crate) struct RequestEnvelope<S> {
    pub(crate) state: S,
    pub(crate) info: ConnectionInfo,
    pub(crate) layouts: LayoutChain,
    pub(crate) rsx_layouts: RsxLayoutChain<S>,
}

impl<S: Clone + Send + Sync + 'static> RequestEnvelope<S> {
    pub(crate) fn take(req: &mut Request) -> poem::Result<Self> {
        req.extensions_mut()
            .remove::<Self>()
            .ok_or_else(|| poem::Error::from_status(StatusCode::INTERNAL_SERVER_ERROR))
    }
}

pub struct Next<S> {
    middlewares: Arc<[Arc<dyn Middleware<S>>]>,
    index: usize,
    terminal: Arc<BoxEndpoint<'static>>,
    pub(crate) error_pages: Option<Arc<ErrorPages<S>>>,
}

impl<S: Clone + Send + Sync + 'static> Next<S> {
    pub(crate) fn new(
        middlewares: Arc<[Arc<dyn Middleware<S>>]>,
        terminal: Arc<BoxEndpoint<'static>>,
        error_pages: Option<Arc<ErrorPages<S>>>,
    ) -> Self {
        Self {
            middlewares,
            index: 0,
            terminal,
            error_pages,
        }
    }

    /// Runs the rest of the chain. An error is answered here, where it left the
    /// chain, so that the middleware outside still sees its page as a response.
    // [spec:frosh:req:app.error-and-not-found+1]
    // [spec:frosh:req:ssr.context-layouts]
    pub(crate) async fn run(
        self,
        mut req: Request,
        state: S,
        info: ConnectionInfo,
        layouts: LayoutChain,
        rsx_layouts: RsxLayoutChain<S>,
    ) -> RouteResult {
        let Some(error_pages) = self.error_pages.clone() else {
            return self.step(req, state, info, layouts, rsx_layouts).await;
        };
        let failed = FailedRequest::capture(&mut req, &state, &info, &layouts, &rsx_layouts);
        match self.step(req, state, info, layouts, rsx_layouts).await {
            Ok(resp) => Ok(resp),
            Err(err) => error_pages.answer(failed, err).await,
        }
    }

    // [spec:frosh:req:app.middleware-chain]
    // [spec:frosh:req:ssr.suspended-components]
    async fn step(
        self,
        mut req: Request,
        state: S,
        info: ConnectionInfo,
        layouts: LayoutChain,
        rsx_layouts: RsxLayoutChain<S>,
    ) -> RouteResult {
        let outcome = if let Some(mw) = self.middlewares.get(self.index).cloned() {
            let next = Next {
                middlewares: Arc::clone(&self.middlewares),
                index: self.index + 1,
                terminal: Arc::clone(&self.terminal),
                error_pages: self.error_pages.clone(),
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
        };
        // The page of a route without a handler, or of a `Middleware` that renders
        // for itself, has not been checked for suspended components yet.
        outcome.and_then(IntoRouteResult::<PlainResponse>::into_route_result)
    }
}

#[cfg(test)]
mod tests {
    use dioxus::prelude::*;

    use crate::context::BoxFuture;
    use crate::{App, Context, FsRoute, FsRouter, Middleware, RouteResult};

    #[component]
    fn Suspended() -> Element {
        let _query = use_resource(std::future::pending::<()>).suspend()?;
        rsx! { "settled" }
    }

    /// Hands back a rendered page as it is, unlike a `middleware_fn`.
    struct RendersItself;

    impl Middleware<()> for RendersItself {
        fn call(&self, ctx: Context<()>) -> BoxFuture<'static, RouteResult> {
            Box::pin(async move {
                if ctx.url().path() != "/middleware" {
                    return ctx.next().await;
                }
                Ok(ctx.render(rsx! { Suspended {} }))
            })
        }
    }

    // [spec:frosh:req:ssr.suspended-components/test]
    #[tokio::test]
    async fn suspended_pages_reach_the_error_pages() -> Result<(), String> {
        struct Report {
            answers: Vec<(&'static str, u16, String)>,
        }

        async fn produce() -> Report {
            let page = |pattern| {
                FsRoute::page(pattern, |_ctx| async {
                    rsx! { Suspended {} }
                })
            };
            let client = App::<()>::new()
                .with(RendersItself)
                .on_error(|_ctx, err| async move { (err.status(), "app page") })
                .fs_routes(FsRouter::default().route(page("/plain")).route(
                    page("/guarded").with_error_handler(|_ctx, err| async move {
                        (err.status(), "route page")
                    }),
                ))
                .test_client();
            let mut answers = Vec::new();
            for path in ["/plain", "/guarded", "/middleware"] {
                let response = client.get(path).send().await.0;
                let status = response.status().as_u16();
                let body = response.into_body().into_string().await.unwrap();
                answers.push((path, status, body));
            }
            Report { answers }
        }

        fn assert_report(Report { answers }: Report) -> Result<(), String> {
            for (path, status, body) in answers {
                let expected = if path == "/guarded" {
                    "route page"
                } else {
                    "app page"
                };
                if status != 500 || body != expected {
                    return Err(format!(
                        "{path}: expected {expected:?}, got {status} {body:?}"
                    ));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}
