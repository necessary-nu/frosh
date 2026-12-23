use frosh::prelude::*;

use crate::State;
use crate::routes::RoutesNamesSlugEditParams;

pub async fn get(ctx: Context<State>) -> RouteResult {
    let params: RoutesNamesSlugEditParams = ctx.typed_params()?;
    Ok(format!("RoutesNamesSlugEditParams {}", params.slug).into())
}
