use std::sync::{Arc, Mutex};

use poem::endpoint::BoxEndpoint;
use poem::http::StatusCode;
use poem::{Endpoint, Request};

use crate::context::{Context, Middleware, RouteResult};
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
    async fn step(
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
        }
    }
}
