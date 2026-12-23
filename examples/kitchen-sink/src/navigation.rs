use std::collections::BTreeMap;
use std::time::Duration;

use frosh::poem::http::StatusCode;
use frosh::poem::web::Form;
use frosh::poem::{FromRequest, RequestBody};
use frosh::prelude::*;

use crate::app::AppState;

fn page(title: &str, body: Element) -> Element {
    rsx! {
        Head { title { "{title}" } }
        nav { "f-client-nav": "true",
            button { id: "load-fast", "f-partial": "/nav/fast", "Load fast" }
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
                form { method: "post", action: "/nav/greet",
                    input { name: "who", value: "Ada & co" }
                    button { id: "greet", name: "how", value: "warmly", "Greet" }
                }
                form { action: "/nav/search", "f-partial": "/nav/results?view=list",
                    input { name: "q", value: "rust islands" }
                    button { id: "search", "Search" }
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
    .post("/nav/greet", |mut ctx| async move {
        let mut body = RequestBody::new(ctx.req_mut().take_body());
        let Form(fields) =
            Form::<BTreeMap<String, String>>::from_request(ctx.req(), &mut body).await?;
        RouteResult::Ok(ctx.render(page("Greeting", rsx! { h1 { "greet {fields:?}" } })))
    })
    .get("/nav/results", |ctx| async move {
        let query = ctx.url().query().unwrap_or_default().to_owned();
        ctx.render(page("Results", rsx! { h1 { "results {query}" } }))
    })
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

    #[tokio::test]
    async fn greeting_reads_a_urlencoded_form() -> Result<(), String> {
        struct Report {
            html: String,
        }

        async fn produce() -> Report {
            let client = build_kitchen_sink_app(Path::new("static"), None, None).test_client();
            let request = client
                .post("/nav/greet")
                .header(
                    "content-type",
                    "application/x-www-form-urlencoded;charset=UTF-8",
                )
                .header("frosh-partial", "true")
                .body("who=Ada+%26+co");
            let response = request.send().await.0;
            Report {
                html: response.into_body().into_string().await.unwrap(),
            }
        }

        fn assert_report(Report { html }: Report) -> Result<(), String> {
            if !html.contains("Ada &#38; co") {
                return Err(format!("the form's fields were lost: {html}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}
