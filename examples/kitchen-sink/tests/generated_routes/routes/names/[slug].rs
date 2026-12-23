use frosh::prelude::*;

use crate::State;
use crate::routes::RoutesNamesSlugParams;

pub async fn get(ctx: Context<State>) -> RouteResult {
    let params: RoutesNamesSlugParams = ctx.typed_params()?;
    Ok(format!("RoutesNamesSlugParams {}", params.slug).into())
}
