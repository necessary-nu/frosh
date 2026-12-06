mod app;
mod context;

pub use app::App;
pub use context::{
    Context, FallibleResponse, Handler, IntoRouteResult, Middleware, Next, PlainResponse,
    RouteResult,
};
pub use poem;

#[cfg(test)]
mod tests {
    use poem::Response;
    use poem::http::{HeaderValue, StatusCode, header};

    use crate::App;

    // [spec:frosh:def:app.builder/test]
    // [spec:frosh:req:app.method-routing/test]
    #[tokio::test]
    async fn method_routing_head_fallback_and_405() {
        let client = App::<()>::new()
            .get("/items", |_ctx| async {
                Response::builder()
                    .status(StatusCode::OK)
                    .header("x-source", "get")
                    .body("item-list")
            })
            .post("/items", |_ctx| async { "created" })
            .put("/items", |_ctx| async { "updated" })
            .delete("/items", |_ctx| async { "deleted" })
            .head("/explicit-head", |_ctx| async {
                Response::builder()
                    .status(StatusCode::NO_CONTENT)
                    .header("x-source", "explicit-head")
                    .finish()
            })
            .all("/any", |ctx| async move { ctx.req().method().to_string() })
            .test_client();

        let res = client.get("/items").send().await;
        res.assert_status_is_ok();
        res.assert_text("item-list").await;

        let res = client.post("/items").send().await;
        res.assert_status_is_ok();
        res.assert_text("created").await;

        let res = client.put("/items").send().await;
        res.assert_status_is_ok();
        res.assert_text("updated").await;

        let res = client.delete("/items").send().await;
        res.assert_status_is_ok();
        res.assert_text("deleted").await;

        let res = client.head("/items").send().await;
        res.assert_status_is_ok();
        res.assert_header("x-source", "get");
        res.assert_text("").await;

        let res = client.head("/explicit-head").send().await;
        res.assert_status(StatusCode::NO_CONTENT);
        res.assert_header("x-source", "explicit-head");

        let res = client.patch("/items").send().await;
        res.assert_status(StatusCode::METHOD_NOT_ALLOWED);
        res.assert_header("allow", "GET, HEAD, POST, PUT, DELETE");

        let res = client.patch("/any").send().await;
        res.assert_status_is_ok();
        res.assert_text("PATCH").await;
    }

    // [spec:frosh:req:app.middleware-chain/test]
    #[tokio::test]
    async fn middleware_chain_order_and_short_circuit() {
        #[derive(Clone, Default)]
        struct ReqState {
            log: Vec<&'static str>,
        }

        let client = App::<ReqState>::new()
            .use_middleware(|mut ctx| async move {
                if ctx.url().path() == "/blocked" {
                    return Ok(Response::builder()
                        .status(StatusCode::UNAUTHORIZED)
                        .body("blocked"));
                }
                ctx.state_mut().log.push("mw1-before");
                let mut res = ctx.next().await?;
                res.headers_mut()
                    .insert("x-mw1", HeaderValue::from_static("after"));
                Ok(res)
            })
            .use_middleware(|mut ctx| async move {
                ctx.state_mut().log.push("mw2-before");
                let mut res = ctx.next().await?;
                res.headers_mut()
                    .insert("x-mw2", HeaderValue::from_static("after"));
                Ok(res)
            })
            .get("/trace", |ctx| async move { ctx.state().log.join(",") })
            .get("/blocked", |_ctx| async { "unreachable" })
            .test_client();

        let res = client.get("/trace").send().await;
        res.assert_status_is_ok();
        res.assert_header("x-mw1", "after");
        res.assert_header("x-mw2", "after");
        res.assert_text("mw1-before,mw2-before").await;

        let res = client.get("/blocked").send().await;
        res.assert_status(StatusCode::UNAUTHORIZED);
        res.assert_header_is_not_exist("x-mw2");
        res.assert_text("blocked").await;
    }

    // [spec:frosh:req:app.redirect-safety/test]
    #[tokio::test]
    async fn redirect_location_and_open_redirect_guard() {
        let client = App::<()>::new()
            .get("/normal", |ctx| async move {
                ctx.redirect("/dashboard", StatusCode::FOUND)
            })
            .get("/evil", |ctx| async move {
                ctx.redirect("//evil.example/phish", StatusCode::SEE_OTHER)
            })
            .get("/triple", |ctx| async move {
                ctx.redirect("///evil.example", StatusCode::TEMPORARY_REDIRECT)
            })
            .test_client();

        let res = client.get("/normal").send().await;
        res.assert_status(StatusCode::FOUND);
        res.assert_header(header::LOCATION, "/dashboard");

        let res = client.get("/evil").send().await;
        res.assert_status(StatusCode::SEE_OTHER);
        res.assert_header(header::LOCATION, "/");

        let res = client.get("/triple").send().await;
        res.assert_status(StatusCode::TEMPORARY_REDIRECT);
        res.assert_header(header::LOCATION, "/");
    }
}
