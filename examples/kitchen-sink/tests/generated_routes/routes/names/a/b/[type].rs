use frosh::prelude::*;

use crate::State;
use crate::routes::RoutesNamesABTypeParams;

pub async fn get(ctx: Context<State>) -> RouteResult {
    let params: RoutesNamesABTypeParams = ctx.typed_params()?;
    Ok(format!("RoutesNamesABTypeParams {}", params.r#type).into())
}
