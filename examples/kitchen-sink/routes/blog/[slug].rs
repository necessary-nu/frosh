use frosh::poem::Response;
use frosh::prelude::*;

use crate::app::AppState;
use crate::routes::RoutesBlogSlugParams;
use crate::routes::blog_slug_islands::LikeButton;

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
            LikeButton { likes: 0 }
        }
    }))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use frosh::prelude::*;

    use super::get;
    use crate::app::AppState;
    use crate::routes::RoutesBlogSlugParams;

    #[tokio::test]
    async fn posts_show_the_island_beside_them() -> Result<(), String> {
        struct Report {
            html: String,
        }

        async fn produce() -> Report {
            let post = FsRoute::new("/blog/:slug").get(|ctx| async { get(ctx).await });
            let app = App::<AppState>::new().fs_routes(FsRouter::default().route(post));
            let response = app.test_client().get("/blog/hello").send().await.0;
            Report {
                html: response.into_body().into_string().await.unwrap(),
            }
        }

        fn assert_report(Report { html }: Report) -> Result<(), String> {
            if !html.contains("Post: hello") || !html.contains("data-frosh-island=\"LikeButton\"") {
                return Err(format!("the post or its island is missing: {html}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    #[test]
    fn blog_route_parses_typed_slug_param() {
        let map = HashMap::from([("slug".to_owned(), "hello".to_owned())]);
        let parsed = RoutesBlogSlugParams::from_params(&map).unwrap();
        assert_eq!(parsed.slug, "hello");
    }
}
