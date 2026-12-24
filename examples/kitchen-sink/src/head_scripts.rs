//! Pages with scripts in their heads, under a policy that knows only a nonce.

use std::time::Duration;

use frosh::poem::Response;
use frosh::poem::http::HeaderValue;
use frosh::poem::http::header::{CONTENT_SECURITY_POLICY, CONTENT_TYPE};
use frosh::prelude::*;
use frosh::serde_json::json;

use crate::app::AppState;
use crate::islands::head::HeadScript;

/// Of the file that records `hashed`.
const HASH: &str = "sha256-ruw+0nPtI7R+zdZtWrad3Ysu83TEZgCgbP+iheokPps=";

pub fn add_script_routes(app: App<AppState>) -> App<AppState> {
    app.get("/lab/ran.js", |ctx| async move {
        let after = ctx.query_param("after").and_then(|ms| ms.parse().ok());
        tokio::time::sleep(Duration::from_millis(after.unwrap_or(0))).await;
        Response::builder()
            .header(CONTENT_TYPE, "text/javascript")
            .body(ran(&ctx.query_param("name").unwrap_or_default()))
    })
    .get("/lab/scripts/:name", |ctx| async move {
        let nonce = ctx.csp_nonce().unwrap_or_default().to_owned();
        let page = script_page(ctx.param("name").unwrap_or_default(), &nonce);
        let mut response = ctx.render(page);
        let policy = format!(
            "script-src 'nonce-{nonce}' '{HASH}' 'strict-dynamic' 'wasm-unsafe-eval'; \
             style-src 'nonce-{nonce}'; style-src-attr 'unsafe-inline'"
        );
        let policy = HeaderValue::try_from(policy).unwrap();
        response
            .headers_mut()
            .append(CONTENT_SECURITY_POLICY, policy);
        response
    })
}

/// A script that records that it ran.
fn ran(name: &str) -> String {
    format!("(window.ran ??= []).push({});", json!(name))
}

fn script_page(name: &str, nonce: &str) -> Element {
    let head = match name {
        "all" => rsx! {
            Head {
                script { r#type: "application/ld+json", r#"{{"@type":"WebPage"}}"# }
                script { nonce, defer: true, src: "/lab/ran.js?name=deferred" }
                script { nonce, r#type: "module", {ran("module")} }
                script { nonce, src: "/lab/ran.js?name=slow&after=150" }
                script { nonce, r#type: "text/plain", src: "/lab/ran.js?name=plain" }
                script { nonce, {ran("after slow")} }
                script { nonce, src: "/lab/ran.js?name=quick" }
                script { nonce, r#async: true, src: "/lab/ran.js?name=async" }
                script { {ran("without a nonce")} }
                script { src: "/lab/ran.js?name=file+without+a+nonce" }
                script { src: "/lab/ran.js?name=hashed", integrity: HASH }
                script { src: "/lab/ran.js?name=another+hash", integrity: "sha256-AAAA" }
                script { nonce: "guess", {ran("with another nonce")} }
                style { nonce, ":root {{ --signed: yes }}" }
            }
        },
        "later" => rsx! {
            Head {
                script { nonce, src: "/lab/ran.js?name=slow&after=150" }
                script { nonce, {ran("later")} }
            }
        },
        "left" => rsx! {
            Head {
                script { nonce, src: "/lab/ran.js?name=left&after=300" }
                script { nonce, {ran("after left")} }
            }
        },
        "map" => rsx! {
            Head {
                script { nonce, id: "map", src: "/lab/ran.js?name=old+map&after=300" }
            }
        },
        "new-map" => rsx! {
            Head { script { nonce, id: "map", {ran("new map")} } }
        },
        "extra" => rsx! {
            Head { script { nonce, {ran("extra")} } }
        },
        _ => rsx! {},
    };
    rsx! {
        {head}
        nav { "f-client-nav": "true",
            for target in ["start", "all", "later", "left", "island", "map"] {
                a { id: "to-{target}", href: "/lab/scripts/{target}", "{target}" }
            }
            for target in ["extra", "new-map"] {
                button { id: "add-{target}", "f-partial": "/lab/scripts/{target}", "Add" }
            }
        }
        Partial { name: "scripts",
            h1 { "{name}" }
            if name == "island" { HeadScript { nonce } }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use frosh::poem::http::header::CONTENT_SECURITY_POLICY;

    use super::HASH;
    use crate::app::build_kitchen_sink_app;

    #[tokio::test]
    async fn a_fragment_has_the_script_it_replaces() -> Result<(), String> {
        struct Report {
            heads: Vec<String>,
        }

        async fn produce() -> Report {
            let client = build_kitchen_sink_app(Path::new("static"), None, None).test_client();
            let mut heads = Vec::new();
            for name in ["map", "new-map"] {
                let request = client.get(format!("/lab/scripts/{name}"));
                let partial = request.header("Frosh-Partial", "true").send().await.0;
                let html = partial.into_body().into_string().await.unwrap();
                heads.push(html.split("</template>").next().unwrap().to_owned());
            }
            Report { heads }
        }

        fn assert_report(Report { heads }: Report) -> Result<(), String> {
            let has_map = |head: &String| head.contains("id=\"map\"");
            if !heads.iter().all(has_map) || heads[0].contains("new map") {
                return Err(format!("two scripts with one id are needed: {heads:?}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    #[tokio::test]
    async fn script_pages_sign_scripts_with_their_nonce() -> Result<(), String> {
        struct Report {
            script: String,
            policies: Vec<String>,
            partial: String,
        }

        async fn produce() -> Report {
            let client = build_kitchen_sink_app(Path::new("static"), None, None).test_client();
            let script = client.get("/lab/ran.js?name=a+%22b%22").send().await.0;
            let request = client.get("/lab/scripts/all");
            let partial = request.header("Frosh-Partial", "true").send().await.0;
            let policies = partial.headers().get_all(CONTENT_SECURITY_POLICY).iter();
            Report {
                policies: policies.map(|v| v.to_str().unwrap().to_owned()).collect(),
                script: script.into_body().into_string().await.unwrap(),
                partial: partial.into_body().into_string().await.unwrap(),
            }
        }

        fn assert_report(
            Report {
                script,
                policies,
                partial,
            }: Report,
        ) -> Result<(), String> {
            if script != r#"(window.ran ??= []).push("a \"b\"");"# {
                return Err(format!("unexpected script: {script}"));
            }
            let strict = policies
                .iter()
                .find(|policy| policy.contains("'strict-dynamic'"));
            let nonce = strict
                .and_then(|policy| policy.split("'nonce-").nth(1)?.split('\'').next())
                .ok_or_else(|| format!("no strict policy in {policies:?}"))?;
            let hashed = partial.contains(&format!("integrity=\"{HASH}\""));
            if !hashed || !strict.is_some_and(|policy| policy.contains(&format!("'{HASH}'"))) {
                return Err(format!("no file is allowed by its hash: {partial}"));
            }
            let signed = format!("nonce=\"{nonce}\"");
            if partial.matches("<script").count() < 11 || partial.matches(&signed).count() != 8 {
                return Err(format!(
                    "expected eight elements with {signed} in {partial}"
                ));
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}
