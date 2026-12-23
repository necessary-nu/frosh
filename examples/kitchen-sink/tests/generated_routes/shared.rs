//! What route files re-export instead of defining.

use frosh::poem::Response;
use frosh::poem::http::StatusCode;
use frosh::prelude::*;

use crate::State;

pub fn guard<S: Clone + Send + Sync + 'static>() -> SharedMiddleware<S> {
    middleware_fn(|ctx: Context<S>| async move {
        if ctx.req().headers().get("authorization").is_none() {
            return Err(HttpError::new(StatusCode::UNAUTHORIZED, "sign in").into());
        }
        ctx.next().await
    })
}

pub fn middleware() -> SharedMiddleware<State> {
    guard()
}

pub fn app_wrapper(inner: String) -> String {
    format!("<app>{inner}</app>")
}

pub fn frame(ctx: &Context<State>, children: Element) -> Element {
    let path = ctx.url().path().to_owned();
    rsx! { main { "data-path": path, {children} } }
}

pub async fn error(_ctx: Context<State>, err: frosh::poem::Error) -> Response {
    Response::builder()
        .status(err.status())
        .body(format!("boundary:{}", err.status().as_u16()))
}

pub async fn echo_method(ctx: Context<State>) -> RouteResult {
    Ok(Response::from(ctx.req().method().as_str().to_lowercase()))
}
