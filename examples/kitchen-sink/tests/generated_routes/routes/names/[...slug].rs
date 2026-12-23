use frosh::prelude::*;

use crate::State;
use crate::routes::RoutesNamesSlugAllParams;

pub async fn get(ctx: Context<State>) -> RouteResult {
    let params: RoutesNamesSlugAllParams = ctx.typed_params()?;
    Ok(format!("RoutesNamesSlugAllParams {}", params.slug).into())
}
