use frosh::poem::Response;
use frosh::prelude::*;

use crate::app::AppState;
use crate::generated::RoutesBlogSlugParams;

pub async fn get(ctx: Context<AppState>) -> frosh::poem::Result<Response> {
    let params: RoutesBlogSlugParams = ctx.typed_params()?;
    let trace = ctx.state().middleware_trace.join(",");
    Ok(ctx.render(rsx! {
        Head {
            title { "Blog: {params.slug}" }
            meta { name: "description", content: "Blog post {params.slug}" }
        }
        article {
            h1 { "Post: {params.slug}" }
            p { "Trace: {trace}" }
        }
    }))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use crate::generated::RoutesBlogSlugParams;
    use frosh::prelude::FromParams;

    #[test]
    fn blog_route_parses_typed_slug_param() {
        let map = HashMap::from([("slug".to_owned(), "hello".to_owned())]);
        let parsed = RoutesBlogSlugParams::from_params(&map).unwrap();
        assert_eq!(parsed.slug, "hello");
    }
}
