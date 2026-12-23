use std::cell::Cell;

use frosh::poem::Response;
use frosh::prelude::*;

use crate::State;

thread_local! {
    static DELETED: Cell<usize> = const { Cell::new(0) };
}

pub async fn get(_ctx: Context<State>) -> &'static str {
    "get"
}

pub async fn head(_ctx: Context<State>) -> Response {
    Response::builder().header("x-handler", "head").finish()
}

pub use crate::shared::echo_method as post;

#[allow(clippy::manual_async_fn)]
pub fn put(_ctx: Context<State>) -> impl Future<Output = &'static str> {
    async { "put" }
}

pub(super) async fn patch(ctx: Context<State>) -> RouteResult {
    crate::shared::echo_method(ctx).await
}

#[allow(non_upper_case_globals)]
pub const delete: fn(Context<State>) -> std::future::Ready<String> = |_ctx| {
    DELETED.set(DELETED.get() + 1);
    std::future::ready("delete".to_owned())
};
