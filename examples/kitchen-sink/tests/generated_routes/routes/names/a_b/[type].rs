use frosh::prelude::*;

use crate::State;
use crate::routes::RoutesNamesABType2Params;

pub async fn get(ctx: Context<State>) -> RouteResult {
    let params: RoutesNamesABType2Params = ctx.typed_params()?;
    Ok(format!("RoutesNamesABType2Params {}", params.r#type).into())
}
