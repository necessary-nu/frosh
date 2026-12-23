use frosh::poem::Response;
use frosh::prelude::*;

use crate::app::AppState;

pub async fn error(_ctx: Context<AppState>, err: frosh::poem::Error) -> Response {
    let status = err.status();
    Response::builder()
        .status(status)
        .body(format!("file-route-error:{}", status.as_u16()))
}
