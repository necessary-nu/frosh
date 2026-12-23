use frosh::poem::http::HeaderValue;
use frosh::prelude::*;

use crate::app::AppState;

pub fn middlewares() -> Vec<SharedMiddleware<AppState>> {
    vec![middleware_fn(|ctx: Context<AppState>| async move {
        let mut res = ctx.next().await?;
        res.headers_mut()
            .insert("x-frosh-file-route", HeaderValue::from_static("true"));
        Ok(res)
    })]
}
