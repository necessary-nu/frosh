use std::sync::{Arc, Mutex};

use poem::endpoint::BoxEndpoint;
use poem::http::StatusCode;
use poem::{Endpoint, Request};

use crate::context::{Context, Middleware, RouteResult};
use crate::info::ConnectionInfo;
use crate::layout::{LayoutChain, RsxLayoutChain};

#[derive(Clone)]
pub(crate) struct ErrorStateSlot<S>(pub(crate) Arc<Mutex<Option<S>>>);

impl<S: Clone> ErrorStateSlot<S> {
    pub(crate) fn update(&self, state: S) {
        if let Ok(mut guard) = self.0.lock() {
            *guard = Some(state);
        }
    }

    pub(crate) fn latest(&self) -> Option<S> {
        self.0.lock().ok().and_then(|g| g.clone())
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
}

impl<S: Clone + Send + Sync + 'static> Next<S> {
    pub(crate) fn new(
        middlewares: Arc<[Arc<dyn Middleware<S>>]>,
        terminal: Arc<BoxEndpoint<'static>>,
    ) -> Self {
        Self {
            middlewares,
            index: 0,
            terminal,
        }
    }

    // [spec:frosh:req:app.middleware-chain]
    // [spec:frosh:req:ssr.context-layouts]
    pub(crate) async fn run(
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
