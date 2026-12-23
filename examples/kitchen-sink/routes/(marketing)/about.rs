use frosh::prelude::*;

use crate::app::AppState;
use crate::routes::marketing_islands::Newsletter;

pub async fn page(_ctx: Context<AppState>) -> Element {
    rsx! {
        section {
            h1 { "About Frosh" }
            a { href: "/about", "About" }
            Newsletter { label: "Subscribe".to_owned() }
            JsIsland {
                module: "marketing_islands/Ticker",
                props: frosh::serde_json::json!({ "symbol": "FROSH" }),
            }
            JsIsland {
                module: "marketing_islands/chunk C#",
                props: frosh::serde_json::json!({ "name": "C#" }),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use frosh::prelude::*;

    use super::page;
    use crate::app::AppState;
    use crate::routes::ROUTE_MANIFEST;

    #[tokio::test]
    async fn about_page_shows_the_islands_beside_it() -> Result<(), String> {
        struct Report {
            html: String,
        }

        async fn produce() -> Report {
            let app = App::<AppState>::new().page("/about", |ctx| async { page(ctx).await });
            let response = app.test_client().get("/about").send().await.0;
            Report {
                html: response.into_body().into_string().await.unwrap(),
            }
        }

        fn assert_report(Report { html }: Report) -> Result<(), String> {
            for island in [
                "data-frosh-island=\"Newsletter\"",
                "data-frosh-js-island=\"marketing_islands/Ticker\"",
                "data-frosh-js-island=\"marketing_islands/chunk C#\"",
            ] {
                if !html.contains(island) {
                    return Err(format!("{island} is missing from {html}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    #[test]
    fn marketing_group_omits_group_prefix() {
        assert!(ROUTE_MANIFEST.iter().any(|r| r.url_pattern == "/about"));
    }
}
