use frosh::prelude::*;

use crate::app::AppState;

pub fn middleware() -> [SharedMiddleware<AppState>; 2] {
    [
        middleware_fn(|mut ctx: Context<AppState>| async move {
            ctx.state_mut().middleware_trace.push("fs-mw-1");
            ctx.next().await
        }),
        middleware_fn(|mut ctx: Context<AppState>| async move {
            ctx.state_mut().middleware_trace.push("fs-mw-2");
            ctx.next().await
        }),
    ]
}
