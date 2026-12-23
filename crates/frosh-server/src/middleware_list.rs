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

// [spec:frosh:req:routing.middleware-forms+1]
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
    layers: Arc<[SharedMiddleware<S>]>,
}

impl<S: Clone + Send + Sync + 'static> MiddlewareGroup<S> {
    // [spec:frosh:req:routing.middleware-forms+1]
    pub fn new(layers: impl IntoMiddlewareStack<S>) -> Self {
        Self {
            layers: layers.into_middleware_stack().into(),
        }
    }

    pub fn into_layers(self) -> Vec<SharedMiddleware<S>> {
        self.layers.to_vec()
    }
}

impl<S: Clone + Send + Sync + 'static> Middleware<S> for MiddlewareGroup<S> {
    fn call(&self, ctx: Context<S>) -> BoxFuture<'static, RouteResult> {
        if self.layers.is_empty() {
            return Box::pin(ctx.next());
        }
        let layers = Arc::clone(&self.layers);
        Box::pin(async move {
            let (req, state, info, layouts, rsx_layouts, outer_next) = ctx.into_parts();
            let error_pages = outer_next
                .as_ref()
                .and_then(|next| next.error_pages.clone());
            let tail = GroupOuterTail {
                outer_next: std::sync::Mutex::new(outer_next),
            };
            let next = crate::chain::Next::new(
                layers,
                Arc::new(poem::EndpointExt::boxed(tail)),
                error_pages,
            );
            next.run(req, state, info, layouts, rsx_layouts).await
        })
    }
}

struct GroupOuterTail<S> {
    outer_next: std::sync::Mutex<Option<crate::chain::Next<S>>>,
}

impl<S: Clone + Send + Sync + 'static> poem::Endpoint for GroupOuterTail<S> {
    type Output = poem::Response;

    async fn call(&self, mut req: poem::Request) -> poem::Result<Self::Output> {
        let env = crate::chain::RequestEnvelope::<S>::take(&mut req)?;
        let outer = self
            .outer_next
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        match outer {
            Some(n) => {
                n.run(req, env.state, env.info, env.layouts, env.rsx_layouts)
                    .await
            }
            None => {
                Context::new_with_rsx(req, env.state, env.info, env.layouts, env.rsx_layouts)
                    .next()
                    .await
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{App, Context};

    use super::{MiddlewareGroup, middleware_fn};

    // [spec:frosh:req:routing.middleware-forms+1/test]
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
