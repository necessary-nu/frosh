use frosh::prelude::*;

use crate::State;
use crate::routes::RoutesNamesByUserIdParams;

pub async fn get(ctx: Context<State>) -> RouteResult {
    let params: RoutesNamesByUserIdParams = ctx.typed_params()?;
    Ok(format!(
        "RoutesNamesByUserIdParams {}",
        params.userId.unwrap_or_default()
    )
    .into())
}
