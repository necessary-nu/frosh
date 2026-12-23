use std::time::Duration;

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
            a { id: "to-slow", href: "/nav/slow", "Slow" }
            a { id: "to-fast", href: "/nav/fast", "Fast" }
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
    .get("/nav/slow", |ctx| async move {
        tokio::time::sleep(Duration::from_millis(400)).await;
        ctx.render(page("Slow", rsx! { h1 { "slow" } }))
    })
    .get("/nav/fast", |ctx| async move {
        ctx.render(page("Fast", rsx! { h1 { "fast" } }))
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::app::build_kitchen_sink_app;

    #[tokio::test]
    async fn navigation_pages_answer_with_their_region() -> Result<(), String> {
        struct Report {
            answers: Vec<(&'static str, u16, String)>,
        }

        async fn produce() -> Report {
            let client = build_kitchen_sink_app(Path::new("static"), None, None).test_client();
            let mut answers = Vec::new();
            for name in ["error", "slow", "fast"] {
                let request = client.get(format!("/nav/{name}"));
                let response = request.header("frosh-partial", "true").send().await.0;
                let status = response.status().as_u16();
                let html = response.into_body().into_string().await.unwrap();
                answers.push((name, status, html));
            }
            Report { answers }
        }

        fn assert_report(Report { answers }: Report) -> Result<(), String> {
            for (name, status, html) in answers {
                let region = format!("<!--frosh-partial:nav:main:replace--><h1>{name}</h1>");
                let expected = if name == "error" { 500 } else { 200 };
                if status != expected || !html.contains(&region) {
                    return Err(format!("/nav/{name} cannot be swapped: {status} {html}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}
