#![cfg(not(target_arch = "wasm32"))]

use frosh::poem::http::header;
use frosh::prelude::*;
use frosh::serde_json::Value;

#[island]
pub fn SidebarWidget(label: String) -> Element {
    rsx! { aside { "{label}" } }
}

#[island]
pub fn FeedWidget(count: i32) -> Element {
    rsx! { span { "items:{count}" } }
}

// [spec:frosh:req:partials.server-protocol/test]
#[tokio::test]
async fn partial_request_scopes_regions_head_and_islands() {
    let client = App::<()>::new()
        .app_wrapper(|inner| {
            format!(
                "<!doctype html><html><head><title>App</title></head><body>{inner}</body></html>"
            )
        })
        .get("/feed", |ctx| async move {
            let is_partial = ctx.is_partial();
            ctx.render(rsx! {
                Head {
                    title { "Feed Updated" }
                }
                div { "data-partial": "{is_partial}",
                    SidebarWidget { label: "outside".to_owned() }
                    Partial { name: "main".to_owned(),
                        FeedWidget { count: 3 }
                    }
                    Partial { name: "ticker".to_owned(), mode: PartialMode::Append,
                        li { "new-entry" }
                    }
                }
            })
        })
        .test_client();

    let full = client.get("/feed").send().await;
    full.assert_status_is_ok();
    full.assert_header(header::VARY, "Frosh-Partial");
    let full_html = full.0.into_body().into_string().await.unwrap();
    assert!(full_html.starts_with("<!doctype html>"));
    assert!(full_html.contains("SidebarWidget"));
    assert!(full_html.contains("FeedWidget"));

    let partial = client
        .get("/feed")
        .header("Frosh-Partial", "true")
        .send()
        .await;
    partial.assert_status_is_ok();
    partial.assert_header(header::VARY, "Frosh-Partial");
    let html = partial.0.into_body().into_string().await.unwrap();

    assert!(!html.contains("<!doctype html>"));
    assert!(!html.contains("SidebarWidget"));
    assert!(html.contains(
        "<template data-frosh-head-delta=\"true\"><title>Feed Updated</title></template>"
    ));
    assert!(html.contains("<!--frosh-partial:main:replace-->"));
    assert!(
        html.contains("<!--frosh-partial:ticker:append--><li>new-entry</li><!--/frosh-partial-->")
    );

    let marker = "<script id=\"__FROSH_STATE__\" type=\"application/json\">";
    let start = html.find(marker).unwrap() + marker.len();
    let end = html[start..].find("</script>").unwrap() + start;
    let payload: Value = frosh::serde_json::from_str(&html[start..end]).unwrap();
    let islands = payload["islands"].as_array().unwrap();
    assert_eq!(islands.len(), 1);
    assert_eq!(islands[0]["name"], "FeedWidget");
    assert_eq!(islands[0]["props"]["count"], 3);
}
