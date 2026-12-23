use frosh::poem::http::StatusCode;
use frosh::prelude::*;

use crate::app::AppState;

fn page(title: &str, body: Element) -> Element {
    rsx! {
        Head { title { "{title}" } }
        nav { "f-client-nav": "true",
            a { id: "to-error", href: "/nav/error", "Error" }
            a { id: "to-gone", href: "/nav/gone", "Gone" }
            a { id: "to-notes", href: "/nav/notes.txt", "Notes" }
            a { id: "to-bare", href: "/nav/bare", "Bare" }
        }
        main { "f-client-nav": "true",
            Partial { name: "nav:main", {body} }
        }
    }
}

/// Pages the browser test walks with and without the Navigation API.
pub fn add_navigation_routes(app: App<AppState>) -> App<AppState> {
    app.get("/nav", |ctx| async move {
        ctx.render(page(
            "Start",
            rsx! {
                h1 { "start" }
                form { method: "post", action: "/nav/refuse",
                    button { id: "refuse", "Refuse" }
                }
            },
        ))
    })
    .get("/nav/error", |ctx| async move {
        ctx.render_with(
            page("Error", rsx! { h1 { "error" } }),
            RenderOptions::default().status(StatusCode::INTERNAL_SERVER_ERROR),
        )
    })
    .get("/nav/notes.txt", |_ctx| async { "<h1>notes</h1>" })
    .get("/nav/bare", |ctx| async move {
        ctx.render(rsx! { h1 { "bare" } })
    })
    .post("/nav/refuse", |_ctx| async { "<refused>" })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::app::build_kitchen_sink_app;

    #[tokio::test]
    async fn error_page_answers_with_its_region() -> Result<(), String> {
        struct Report {
            status: u16,
            html: String,
        }

        async fn produce() -> Report {
            let client = build_kitchen_sink_app(Path::new("static"), None, None).test_client();
            let request = client.get("/nav/error").header("frosh-partial", "true");
            let response = request.send().await.0;
            Report {
                status: response.status().as_u16(),
                html: response.into_body().into_string().await.unwrap(),
            }
        }

        fn assert_report(Report { status, html }: Report) -> Result<(), String> {
            if status != 500
                || !html.contains("<!--frosh-partial:nav:main:replace--><h1>error</h1>")
            {
                return Err(format!(
                    "expected a swappable error page, got {status}: {html}"
                ));
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}
