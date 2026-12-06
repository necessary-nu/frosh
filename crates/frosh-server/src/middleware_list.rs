use std::sync::Arc;

use crate::context::{BoxFuture, Context, FnMiddleware, IntoRouteResult, Middleware, RouteResult};

pub type SharedMiddleware<S> = Arc<dyn Middleware<S>>;

pub fn middleware_fn<S, F, Fut, R, M>(f: F) -> SharedMiddleware<S>
where
    S: Send + Sync + 'static,
    M: 'static,
    F: Fn(Context<S>) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = R> + Send + 'static,
    R: IntoRouteResult<M>,
{
    Arc::new(FnMiddleware::new(f))
}

pub trait IntoMiddlewareStack<S> {
    fn into_middleware_stack(self) -> Vec<SharedMiddleware<S>>;
}

// [spec:frosh:req:routing.middleware-forms]
impl<S: Send + Sync + 'static> IntoMiddlewareStack<S> for SharedMiddleware<S> {
    fn into_middleware_stack(self) -> Vec<SharedMiddleware<S>> {
        vec![self]
    }
}

impl<S: Send + Sync + 'static> IntoMiddlewareStack<S> for Vec<SharedMiddleware<S>> {
    fn into_middleware_stack(self) -> Vec<SharedMiddleware<S>> {
        self
    }
}

impl<S: Send + Sync + 'static> IntoMiddlewareStack<S> for &[SharedMiddleware<S>] {
    fn into_middleware_stack(self) -> Vec<SharedMiddleware<S>> {
        self.to_vec()
    }
}

impl<S: Send + Sync + 'static, const N: usize> IntoMiddlewareStack<S> for [SharedMiddleware<S>; N] {
    fn into_middleware_stack(self) -> Vec<SharedMiddleware<S>> {
        self.into_iter().collect()
    }
}

pub struct MiddlewareGroup<S> {
    layers: Vec<SharedMiddleware<S>>,
}

impl<S: Clone + Send + Sync + 'static> MiddlewareGroup<S> {
    // [spec:frosh:req:routing.middleware-forms]
    pub fn new(layers: impl IntoMiddlewareStack<S>) -> Self {
        Self {
            layers: layers.into_middleware_stack(),
        }
    }

    pub fn into_layers(self) -> Vec<SharedMiddleware<S>> {
        self.layers
    }
}

impl<S: Clone + Send + Sync + 'static> Middleware<S> for MiddlewareGroup<S> {
    fn call(&self, ctx: Context<S>) -> BoxFuture<'static, RouteResult> {
        let layers = self.layers.clone();
        Box::pin(async move { run_group(layers, 0, ctx).await })
    }
}

fn run_group<S: Clone + Send + Sync + 'static>(
    layers: Vec<SharedMiddleware<S>>,
    idx: usize,
    ctx: Context<S>,
) -> BoxFuture<'static, RouteResult> {
    Box::pin(async move {
        if idx >= layers.len() {
            return ctx.next().await;
        }
        let current = Arc::clone(&layers[idx]);
        let (req, state, info, layouts, rsx_layouts, outer_next) = ctx.into_parts();
        let tail = GroupTail {
            layers,
            next_idx: idx + 1,
            outer_next: std::sync::Mutex::new(outer_next),
        };
        let next =
            crate::context::Next::new(Arc::from([]), Arc::new(poem::EndpointExt::boxed(tail)));
        let child_ctx = Context::with_next_rsx(req, state, info, layouts, rsx_layouts, next);
        current.call(child_ctx).await
    })
}

struct GroupTail<S> {
    layers: Vec<SharedMiddleware<S>>,
    next_idx: usize,
    outer_next: std::sync::Mutex<Option<crate::context::Next<S>>>,
}

impl<S: Clone + Send + Sync + 'static> poem::Endpoint for GroupTail<S> {
    type Output = poem::Response;

    async fn call(&self, mut req: poem::Request) -> poem::Result<Self::Output> {
        let env = req
            .extensions_mut()
            .remove::<crate::context::RequestEnvelope<S>>()
            .ok_or_else(|| {
                poem::Error::from_status(poem::http::StatusCode::INTERNAL_SERVER_ERROR)
            })?;
        let outer = self
            .outer_next
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        let ctx = match outer {
            Some(n) => {
                Context::with_next_rsx(req, env.state, env.info, env.layouts, env.rsx_layouts, n)
            }
            None => Context::new_with_rsx(req, env.state, env.info, env.layouts, env.rsx_layouts),
        };
        run_group(self.layers.clone(), self.next_idx, ctx).await
    }
}

#[cfg(test)]
mod tests {
    use crate::{App, Context};

    use super::{MiddlewareGroup, middleware_fn};

    // [spec:frosh:req:routing.middleware-forms/test]
    #[tokio::test]
    async fn middleware_accepts_single_and_sequence_in_order() {
        #[derive(Clone, Default)]
        struct Trace(Vec<&'static str>);

        let single = middleware_fn(|mut ctx: Context<Trace>| async move {
            ctx.state_mut().0.push("root");
            ctx.next().await
        });
        let m1 = middleware_fn(|mut ctx: Context<Trace>| async move {
            ctx.state_mut().0.push("blog-1");
            ctx.next().await
        });
        let m2 = middleware_fn(|mut ctx: Context<Trace>| async move {
            ctx.state_mut().0.push("blog-2");
            ctx.next().await
        });
        let slice_arr = [m1, m2];

        let client = App::<Trace>::new()
            .with(MiddlewareGroup::new(single))
            .with(MiddlewareGroup::new(&slice_arr[..]))
            .get("/post", |ctx| async move { ctx.state().0.join(">") })
            .test_client();

        let res = client.get("/post").send().await;
        res.assert_status_is_ok();
        res.assert_text("root>blog-1>blog-2").await;
    }
}
