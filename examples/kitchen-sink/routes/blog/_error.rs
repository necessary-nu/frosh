use frosh::poem::Response;
use frosh::prelude::*;

use crate::app::AppState;

pub async fn error(_ctx: Context<AppState>, err: frosh::poem::Error) -> Response {
    Response::builder()
        .status(err.status())
        .body(format!("blog-error:{}", err.status().as_u16()))
}
