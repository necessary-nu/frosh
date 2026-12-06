pub use frosh_core::*;

#[cfg(not(target_arch = "wasm32"))]
pub use frosh_server::{
    App, ConnectionInfo, Context, ErrorHandler, FallibleResponse, Handler, IntoRouteResult,
    LayoutChain, LayoutFn, Middleware, Next, PlainResponse, RouteConfig, RouteResult,
};

pub mod prelude {
    pub use frosh_core::IS_BROWSER;

    #[cfg(not(target_arch = "wasm32"))]
    pub use frosh_server::{
        App, ConnectionInfo, Context, ErrorHandler, FallibleResponse, Handler, IntoRouteResult,
        LayoutChain, LayoutFn, Middleware, Next, PlainResponse, RouteConfig, RouteResult,
    };
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use crate::prelude::*;

    #[tokio::test]
    async fn prelude_exposes_app_builder_and_is_browser() {
        const { assert!(!IS_BROWSER) };
        let client = App::<()>::new()
            .get("/ping", |_ctx| async { "pong" })
            .test_client();
        let res = client.get("/ping").send().await;
        res.assert_status_is_ok();
        res.assert_text("pong").await;
    }
}
