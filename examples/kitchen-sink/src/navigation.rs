use std::collections::BTreeMap;
use std::time::Duration;

use frosh::poem::http::{Method, StatusCode};
use frosh::poem::web::Form;
use frosh::poem::{FromRequest, IntoResponse, RequestBody, Response};
use frosh::prelude::*;

use crate::app::AppState;
use crate::islands::{Counter, Signup};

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
            a { id: "to-report", href: "/nav/report", download: "report.csv", "Report" }
            a { id: "to-once", href: "/nav/again#total", "Once again" }
            a { id: "to-partner", href: "/nav/partner", "Partner" }
            a { id: "to-named", href: "/nav/named", "Named fields" }
            a { id: "to-named-again", href: "/nav/named/again", "Named fields again" }
            a { id: "to-images", href: "/nav/images", "Named images" }
            a { id: "to-fast", href: "/nav/fast", "Fast" }
            a { id: "to-total", href: "/nav/long#total", "f-view-transition": "true", "Total" }
            form { id: "live", action: "/nav/results",
                input { name: "q" }
            }
            a { id: "to-page-2", href: "/nav/feed?page=2", "Page 2" }
            a { id: "to-page-3", href: "/nav/feed?page=3", "Page 3" }
        }
        main { "f-client-nav": "true", style: "min-height: 2000px",
            Partial { name: "nav:main", {body} }
            Partial { name: "nav:feed", mode: PartialMode::Append }
        }
    }
}

/// Names of fields that hide what a form element has from the DOM.
const DOM_NAMES: [&str; 26] = [
    "action",
    "childNodes",
    "children",
    "closest",
    "contains",
    "firstChild",
    "getAttribute",
    "hasAttribute",
    "insertBefore",
    "isConnected",
    "method",
    "moveBefore",
    "nextSibling",
    "nodeType",
    "ownerDocument",
    "parentElement",
    "parentNode",
    "previousSibling",
    "querySelector",
    "querySelectorAll",
    "remove",
    "removeAttribute",
    "removeChild",
    "setAttribute",
    "tagName",
    "target",
];

/// Names of images that hide what the document has from the DOM.
const DOCUMENT_NAMES: [&str; 20] = [
    "activeElement",
    "addEventListener",
    "adoptNode",
    "baseURI",
    "body",
    "characterSet",
    "createElement",
    "createElementNS",
    "createTextNode",
    "createTreeWalker",
    "documentElement",
    "getAttribute",
    "head",
    "implementation",
    "importNode",
    "nodeType",
    "parentNode",
    "removeEventListener",
    "startViewTransition",
    "title",
];

fn named_images() -> Element {
    rsx! {
        for name in DOCUMENT_NAMES {
            img { "name": name, alt: "" }
        }
        a { id: "to-long", href: "/nav/long#total", "f-view-transition": "true", "Long" }
        form { method: "post", action: "/nav/greet",
            button { id: "greet-named", name: "who", value: "Bo", "Greet" }
        }
        Counter { initial: 5 }
    }
}

fn named_form(part: &str) -> Element {
    rsx! {
        form { id: "named", action: "/nav/results",
            for name in DOM_NAMES {
                input { r#type: "hidden", name }
            }
            Partial { name: "nav:part", p { "{part} part" } }
            Counter { initial: 3 }
            a { id: "to-part", href: "/nav/part", "Part" }
            button { id: "send-named", "Send" }
        }
        Signup { seats: part.len() as i32, frosh_key: "signup" }
    }
}

/// The same server under its other name, which a browser takes for another site.
fn other_site(ctx: &Context<AppState>, path: &str) -> String {
    let host = ctx.req().header("host").unwrap_or_default();
    format!("http://{}{path}", host.replace("127.0.0.1", "localhost"))
}

/// Answers what the other site got. It takes forms from everywhere, so it comes
/// before the app's own check of where a form is from.
pub fn payment_site() -> MiddlewareGroup<AppState> {
    MiddlewareGroup::new(middleware_fn(|mut ctx: Context<AppState>| async move {
        if ctx.req().method() != Method::POST || ctx.url().path() != "/nav/paid" {
            return ctx.next().await;
        }
        let names = ["content-type", "origin", "referer", "sec-fetch-site"];
        let from = names.map(|name| ctx.req().header(name).unwrap_or("-").to_owned());
        let body = ctx.req_mut().take_body().into_string().await?;
        Ok(format!("paid by {} {body:?}", from.join(" ")).into_response())
    }))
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
                form { method: "post", action: "/nav/receipt",
                    button { id: "receipt", "Receipt" }
                }
                form { method: "post", action: "/nav/greet",
                    input { name: "who", value: "Ada & co" }
                    button { id: "greet", name: "how", value: "warmly", "Greet" }
                }
                for charset in ["windows-1252", "utf8"] {
                    form { method: "post", action: "/nav/encoded", "accept-charset": charset,
                        button { id: "send-{charset}", name: "name", value: "Bjørn", "Send in {charset}" }
                    }
                }
                form { method: "post", action: "/nav/save",
                    button { id: "save", "Save" }
                }
                form { method: "post", action: "/nav/pay",
                    button { id: "pay", "Pay" }
                }
                form { method: "post", action: "/nav/pay/kept",
                    input { name: "note", value: "a & b" }
                    input { name: "receipt", r#type: "file" }
                    button { id: "pay-kept", name: "by", value: "card", "Pay by POST" }
                    button { id: "pay-kept-file", name: "by", value: "invoice",
                        formenctype: "multipart/form-data",
                        "Pay with a receipt"
                    }
                    button { id: "pay-kept-partial", name: "by", value: "wallet",
                        "f-partial": "/nav/pay/kept",
                        "Pay in place"
                    }
                }
                form { method: "post", action: "/nav/refuse/",
                    button { id: "refuse-moved", "Refuse at the old address" }
                }
                form { method: "post", action: "/nav/welcome", "f-partial": "/nav/greet/",
                    button { id: "greet-moved", name: "who", value: "Bo", "Greet at the old address" }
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
    .post("/nav/receipt", |_ctx| async {
        // A document that frosh did not render, as a proxy may answer too.
        Response::builder()
            .content_type("text/html")
            .body("<html lang=\"fr\"><head><title>Receipt</title><style>h1 { color: rgb(1, 2, 3) }</style></head><body><h1>receipt</h1></body></html>")
    })
    .get("/nav/again", |ctx| async move {
        ctx.redirect("/nav/once", StatusCode::FOUND)
    })
    .get("/nav/once", |ctx| async move {
        if ctx.is_partial() {
            tokio::time::sleep(Duration::from_millis(150)).await;
            return "only a page load shows this".into_response();
        }
        ctx.render(page("Once", rsx! { h1 { "once" } }))
    })
    .post("/nav/greet", |mut ctx| async move {
        let mut body = RequestBody::new(ctx.req_mut().take_body());
        let Form(fields) =
            Form::<BTreeMap<String, String>>::from_request(ctx.req(), &mut body).await?;
        RouteResult::Ok(ctx.render(page("Greeting", rsx! { h1 { "greet {fields:?}" } })))
    })
    .post("/nav/encoded", |mut ctx| async move {
        let body = ctx.req_mut().take_body().into_string().await?;
        frosh::poem::Result::Ok(ctx.render(page("Encoded", rsx! { h1 { "got {body}" } })))
    })
    .post("/nav/save", |ctx| async move {
        ctx.redirect("/nav/fast", StatusCode::SEE_OTHER)
    })
    .get("/nav/partner", |ctx| async move {
        ctx.redirect(&other_site(&ctx, "/nav/paid?by=link"), StatusCode::FOUND)
    })
    .post("/nav/pay", |ctx| async move {
        ctx.redirect(
            &other_site(&ctx, "/nav/paid?by=form"),
            StatusCode::SEE_OTHER,
        )
    })
    .post("/nav/pay/kept", |ctx| async move {
        ctx.redirect(
            &other_site(&ctx, "/nav/paid"),
            StatusCode::TEMPORARY_REDIRECT,
        )
    })
    .get("/nav/paid", |ctx| async move {
        format!("paid, partial: {}", ctx.is_partial())
    })
    .get("/nav/feed", |ctx| async move {
        let page = ctx.query_param("page").unwrap_or_default();
        ctx.render(rsx! {
            Partial { name: "nav:feed", mode: PartialMode::Append, li { "item {page}" } }
        })
    })
    .get("/nav/long", |ctx| async move {
        ctx.render(page(
            "Long",
            rsx! {
                h1 { "long" }
                div { style: "height: 3000px" }
                h2 { id: "total", "Total" }
                div { style: "height: 3000px" }
            },
        ))
    })
    .get("/nav/results", |ctx| async move {
        let query = ctx.url().query().unwrap_or_default().to_owned();
        ctx.render(page("Results", rsx! { h1 { "results {query}" } }))
    })
    .get("/nav/report", |_ctx| async {
        tokio::time::sleep(Duration::from_millis(400)).await;
        Response::builder()
            .content_type("text/csv")
            .header("content-disposition", "attachment; filename=report.csv")
            .body("a,b")
    })
    .get("/nav/slow", |ctx| async move {
        tokio::time::sleep(Duration::from_millis(400)).await;
        ctx.render(page("Slow", rsx! { h1 { "slow" } }))
    })
    .get("/nav/named", |ctx| async move {
        ctx.render(page("Named", named_form("first")))
    })
    .get("/nav/named/again", |ctx| async move {
        ctx.render(page("Named again", named_form("fourth")))
    })
    .get("/nav/images", |ctx| async move {
        ctx.render(page("Images", named_images()))
    })
    .get("/nav/part", |ctx| async move {
        ctx.render(rsx! {
            Partial { name: "nav:part", p { "second part" } }
        })
    })
    .get("/nav/fast", |ctx| async move {
        ctx.render(page("Fast", rsx! { h1 { "fast" } }))
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::{Duration, Instant};

    use crate::app::build_kitchen_sink_app;

    #[tokio::test]
    async fn navigation_pages_answer_with_their_region() -> Result<(), String> {
        struct Report {
            answers: Vec<(&'static str, u16, String)>,
        }

        async fn produce() -> Report {
            let client = build_kitchen_sink_app(Path::new("static"), None, None).test_client();
            let mut answers = Vec::new();
            for name in ["error", "slow", "fast", "long"] {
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

    #[tokio::test]
    async fn encoded_forms_show_what_arrived() -> Result<(), String> {
        struct Report {
            start: String,
            html: String,
        }

        async fn produce() -> Report {
            let client = build_kitchen_sink_app(Path::new("static"), None, None).test_client();
            let start = client.get("/nav").send().await.0;
            let request = client.post("/nav/encoded").body("name=Bj%F8rn");
            let response = request.send().await.0;
            Report {
                start: start.into_body().into_string().await.unwrap(),
                html: response.into_body().into_string().await.unwrap(),
            }
        }

        fn assert_report(Report { start, html }: Report) -> Result<(), String> {
            if !start.contains("accept-charset=\"windows-1252\"") {
                return Err(format!("no form asks for another encoding: {start}"));
            }
            if !html.contains("got name=Bj%F8rn") {
                return Err(format!("the page hides the bytes: {html}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    #[tokio::test]
    async fn feed_appends_the_requested_page() -> Result<(), String> {
        struct Report {
            html: String,
        }

        async fn produce() -> Report {
            let client = build_kitchen_sink_app(Path::new("static"), None, None).test_client();
            let request = client.get("/nav/feed?page=2");
            let response = request.header("frosh-partial", "true").send().await.0;
            Report {
                html: response.into_body().into_string().await.unwrap(),
            }
        }

        fn assert_report(Report { html }: Report) -> Result<(), String> {
            if !html.contains("<!--frosh-partial:nav:feed:append--><li>item 2</li>") {
                return Err(format!("expected one item to append: {html}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    #[tokio::test]
    async fn payment_redirect_leads_to_the_other_site() -> Result<(), String> {
        struct Report {
            page: String,
            named: Vec<Option<String>>,
            paid: String,
            paid_by_form: String,
        }

        async fn produce() -> Report {
            let client = build_kitchen_sink_app(Path::new("static"), None, None).test_client();
            let page = client.get("/nav").send().await.0;
            let mut named = Vec::new();
            for request in [
                client.post("/nav/pay"),
                client.post("/nav/pay/kept"),
                client.get("/nav/partner"),
            ] {
                let request = request.header("host", "127.0.0.1:8080");
                let response = request.header("frosh-partial", "true").send().await.0;
                let target = response.headers().get("frosh-location");
                named.push(target.map(|target| target.to_str().unwrap().to_owned()));
            }
            let paid = client.get("/nav/paid").send().await.0;
            let form = client.post("/nav/paid").content_type("text/plain");
            let paid_by_form = form.header("origin", "https://shop.example");
            let paid_by_form = paid_by_form.body("a\r\nb").send().await.0;
            Report {
                page: page.into_body().into_string().await.unwrap(),
                named,
                paid: paid.into_body().into_string().await.unwrap(),
                paid_by_form: paid_by_form.into_body().into_string().await.unwrap(),
            }
        }

        fn assert_report(
            Report {
                page,
                named,
                paid,
                paid_by_form,
            }: Report,
        ) -> Result<(), String> {
            let in_place = r#"value="wallet" f-partial="/nav/pay/kept""#;
            if !page.contains(in_place) {
                return Err(format!("no button pays through an f-partial: {page}"));
            }
            let site = "http://localhost:8080/nav/paid";
            let expected = [
                Some(format!("{site}?by=form")),
                Some(site.to_owned()),
                Some(format!("{site}?by=link")),
            ];
            if paid_by_form != r#"paid by text/plain https://shop.example - - "a\r\nb""# {
                return Err(format!(
                    "the payment site hides what it got: {paid_by_form}"
                ));
            }
            if named != expected || paid != "paid, partial: false" {
                return Err(format!("unexpected payment flow: {named:?}, {paid}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    #[tokio::test]
    async fn moved_form_is_sent_on_and_answered() -> Result<(), String> {
        struct Report {
            moved: (u16, Option<String>),
            answer: (Option<String>, String),
        }

        async fn produce() -> Report {
            let client = build_kitchen_sink_app(Path::new("static"), None, None).test_client();
            let send = |path: &'static str| {
                let request = client.post(path).header("frosh-partial", "true");
                async move { request.send().await.0 }
            };
            let read = |response: &frosh::poem::Response, name: &str| {
                let value = response.headers().get(name)?.to_str().ok()?;
                Some(value.to_owned())
            };
            let moved = send("/nav/refuse/").await;
            let answer = send("/nav/refuse").await;
            Report {
                moved: (moved.status().as_u16(), read(&moved, "location")),
                answer: (
                    read(&answer, "frosh-method"),
                    answer.into_body().into_string().await.unwrap(),
                ),
            }
        }

        fn assert_report(Report { moved, answer }: Report) -> Result<(), String> {
            if moved != (308, Some("/nav/refuse".to_owned())) {
                return Err(format!("the slash should be redirected away: {moved:?}"));
            }
            if answer != (Some("POST".to_owned()), "<refused>".to_owned()) {
                return Err(format!("the answer does not name its method: {answer:?}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:partials.form-field-names+2/test]
    #[tokio::test]
    async fn a_form_holds_a_region_and_an_island() -> Result<(), String> {
        struct Report {
            page: String,
            form: String,
            part: String,
            images: String,
        }

        async fn produce() -> Report {
            let client = build_kitchen_sink_app(Path::new("static"), None, None).test_client();
            let mut bodies = Vec::new();
            for url in ["/nav/named", "/nav/part", "/nav/images"] {
                let request = client.get(url).header("frosh-partial", "true");
                let response = request.send().await.0;
                bodies.push(response.into_body().into_string().await.unwrap());
            }
            let [page, part, images] = bodies.try_into().unwrap();
            let (_, form) = page.split_once("<form id=\"named\"").unwrap();
            let (form, _) = form.split_once("</form>").unwrap();
            Report {
                form: form.to_owned(),
                part,
                images,
                page,
            }
        }

        fn assert_report(
            Report {
                page,
                form,
                part,
                images,
            }: Report,
        ) -> Result<(), String> {
            for held in [
                "name=\"getAttribute\"",
                "<!--frosh-partial:nav:part:replace--><p>first part</p>",
                "data-frosh-island=\"Counter\"",
            ] {
                if !form.contains(held) {
                    return Err(format!("the form lacks {held}: {form}"));
                }
            }
            if !part.contains("<!--frosh-partial:nav:part:replace--><p>second part</p>") {
                return Err(format!("the part would load as a page: {part}"));
            }
            if !page.contains("<form data-frosh-island=\"Signup\"") {
                return Err(format!("no island is a form itself: {page}"));
            }
            if !images.contains(" name=\"body\"") {
                return Err(format!("nothing is named after the body: {images}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    #[tokio::test]
    async fn some_answers_cannot_be_swapped() -> Result<(), String> {
        struct Report {
            receipt: String,
            fetched: String,
            loaded: String,
            waited: Duration,
            report_type: Option<String>,
        }

        async fn produce() -> Report {
            let client = build_kitchen_sink_app(Path::new("static"), None, None).test_client();
            let mut bodies = Vec::new();
            let began = Instant::now();
            for request in [
                client.post("/nav/receipt").header("frosh-partial", "true"),
                client.get("/nav/once").header("frosh-partial", "true"),
                client.get("/nav/once"),
            ] {
                let response = request.send().await.0;
                bodies.push(response.into_body().into_string().await.unwrap());
            }
            let [receipt, fetched, loaded] = bodies.try_into().unwrap();
            let waited = began.elapsed();
            let report = client.get("/nav/report").send().await.0;
            Report {
                receipt,
                fetched,
                loaded,
                waited,
                report_type: report.content_type().map(str::to_owned),
            }
        }

        fn assert_report(
            Report {
                receipt,
                fetched,
                loaded,
                waited,
                report_type,
            }: Report,
        ) -> Result<(), String> {
            if receipt.contains("frosh-") || !receipt.contains("<style>") {
                return Err(format!("frosh rendered the receipt: {receipt}"));
            }
            if fetched != "only a page load shows this" {
                return Err(format!("the runtime could swap this: {fetched}"));
            }
            if waited < Duration::from_millis(150) {
                return Err("nobody can click a link before the answer".to_owned());
            }
            if report_type.as_deref() != Some("text/csv") {
                return Err(format!("the report is no file: {report_type:?}"));
            }
            if !loaded.contains("<h1>once</h1>") {
                return Err(format!("a load shows no page: {loaded}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}
