use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use dioxus::prelude::*;
use frosh_core::island::render_island_boundary;
use frosh_core::json::{Json, JsonError};
use frosh_core::serde::de::DeserializeOwned;
use frosh_core::{Document, Head, IslandSignal, Partial, PartialMode, Slot, SlotView};
use frosh_server::App;
use poem::Response;
use poem::http::{StatusCode, header};
use serde_json::json;
use tokio::sync::Notify;

use super::TestAppContext;
use crate::islands::TestIslandRegistry;

fn field<T: DeserializeOwned>(props: &Json, name: &str) -> Result<T, JsonError> {
    let mut map: HashMap<String, Json> = props.read()?;
    map.remove(name).unwrap_or_default().read()
}

#[derive(Clone, PartialEq)]
struct KeptCounterProps {
    label: String,
    shared: IslandSignal<String>,
}

fn kept_counter(props: KeptCounterProps) -> Element {
    let mut local = use_signal(|| 0i32);
    let shared = props.shared.bind_signal();
    let label = props.label;
    rsx! {
        div { class: "kept-widget",
            span { class: "label", "{label}" }
            span { class: "local", "{local}" }
            span { class: "shared", "{shared}" }
            button {
                class: "bump",
                onclick: move |_| local += 1,
                "Bump"
            }
        }
    }
}

#[component]
fn KeptCounterSsr(label: String, shared: IslandSignal<String>, frosh_key: String) -> Element {
    let wire = json!({ "label": &label, "shared": &shared });
    render_island_boundary(
        "KeptCounter",
        None,
        Some(frosh_key),
        wire,
        KeptCounterProps { label, shared },
        kept_counter,
    )
}

fn build_test_app() -> (App<()>, TestIslandRegistry) {
    let reg = TestIslandRegistry::new();
    reg.register(
        "KeptCounter",
        |props| {
            Ok(KeptCounterProps {
                label: field(props, "label")?,
                shared: field(props, "shared")?,
            })
        },
        kept_counter,
    );

    let app = App::<()>::new()
        .get("/", |ctx| async move {
            let theme = IslandSignal::named("theme", "light".to_owned());
            ctx.render(rsx! {
                Document {
                    Head { title { "Home" } }
                    div { "f-client-nav": "true",
                        nav {
                            a { id: "to-about", href: "/about", "About" }
                            a { id: "to-full", href: "/full", "f-client-nav": "false", "Full" }
                            a { id: "to-partial-url", href: "/about", "f-partial": "/frag", "Frag" }
                        }
                        Partial { name: "main", mode: PartialMode::Replace,
                            h1 { "Welcome Home" }
                            KeptCounterSsr {
                                label: "home-prop".to_owned(),
                                shared: theme,
                                frosh_key: "hero".to_owned(),
                            }
                        }
                        Partial { name: "feed", mode: PartialMode::Append,
                            p { class: "entry", "first" }
                        }
                    }
                }
            })
        })
        .get("/about", |ctx| async move {
            let theme = IslandSignal::named("theme", "dark".to_owned());
            ctx.render(rsx! {
                Document {
                    Head { title { "About" } }
                    div { "f-client-nav": "true",
                        Partial { name: "main", mode: PartialMode::Replace,
                            h1 { "About Frosh" }
                            KeptCounterSsr {
                                label: "about-prop".to_owned(),
                                shared: theme,
                                frosh_key: "hero".to_owned(),
                            }
                        }
                    }
                }
            })
        })
        .get("/frag", |ctx| async move {
            ctx.render(rsx! {
                Partial { name: "feed", mode: PartialMode::Append,
                    p { class: "entry", "second" }
                }
            })
        })
        .get("/full", |ctx| async move {
            ctx.render(rsx! {
                Document {
                    Head { title { "Full Load" } }
                    h1 { "Loaded In Full" }
                }
            })
        })
        .get("/login", |ctx| async move {
            let user = ctx
                .req()
                .header("cookie")
                .and_then(|hdr| {
                    hdr.split(';')
                        .find_map(|p| p.trim().strip_prefix("session="))
                })
                .unwrap_or_default()
                .to_owned();
            ctx.render(rsx! {
                Document {
                    Head { title { "Login" } }
                    p { id: "who", "user:{user}" }
                    form { id: "login-form", method: "post", action: "/login",
                        input { r#type: "text", name: "name", value: "" }
                        input { r#type: "checkbox", name: "remember", value: "yes" }
                        button { r#type: "submit", name: "intent", value: "go", "Sign in" }
                    }
                    form {
                        id: "mp-form",
                        method: "post",
                        action: "/upload",
                        enctype: "multipart/form-data",
                        input { r#type: "text", name: "caption", value: "" }
                        button { r#type: "submit", "Send" }
                    }
                }
            })
        })
        .post("/login", |mut ctx| async move {
            let body = ctx
                .req_mut()
                .take_body()
                .into_string()
                .await
                .unwrap_or_default();
            let form: HashMap<String, String> = form_urlencoded::parse(body.as_bytes())
                .into_owned()
                .collect();
            let name = form.get("name").cloned().unwrap_or_default();
            let remember = form.get("remember").cloned().unwrap_or_default();
            let intent = form.get("intent").cloned().unwrap_or_default();
            let cookie = format!("session={name}-{remember}-{intent}; Path=/; Max-Age=60");
            Response::builder()
                .status(StatusCode::SEE_OTHER)
                .header(header::SET_COOKIE, cookie)
                .header(header::LOCATION, "/login")
                .finish()
        })
        .post("/upload", |mut ctx| async move {
            let body = ctx
                .req_mut()
                .take_body()
                .into_string()
                .await
                .unwrap_or_default();
            ctx.render(rsx! {
                Document {
                    p { id: "mp-body", "{body}" }
                }
            })
        });

    (app, reg)
}

// [spec:frosh:req:testing.browser/test]
#[test]
fn partials_keyed_islands_f_client_nav_and_history() -> Result<(), String> {
    struct Report {
        after_partial_heading: String,
        after_partial_title: Option<String>,
        kept_local_state: String,
        kept_updated_label: String,
        replaced_signal: String,
        was_partial_request: bool,
        feed_entries_after_append: Vec<String>,
        f_partial_kept_url: String,
        after_back_path: String,
        after_forward_path: String,
        full_nav_was_partial: bool,
    }

    fn produce() -> Report {
        let cx = TestAppContext::new();
        let (app, islands) = build_test_app();
        let test_app = cx.mount_app_with_islands(app, islands).unwrap();
        let mut page = test_app.open("/").unwrap();

        // Bump local signal inside keyed island before client-nav partial swap.
        page.click("button.bump").unwrap();
        page.click("#to-about").unwrap();

        let was_partial_request = page.last_request().is_some_and(|r| r.is_partial);
        let after_partial_heading = page.find("h1").unwrap().text();
        let after_partial_title = page.title();
        let kept_local_state = page.find(".kept-widget .local").unwrap().text();
        let kept_updated_label = page.find(".kept-widget .label").unwrap().text();
        let replaced_signal = page.find(".kept-widget .shared").unwrap().text();

        // Append partial via f-partial keeps URL at href (/about).
        page.click("#to-partial-url").unwrap();
        let feed_entries_after_append: Vec<String> = page
            .query_all("p.entry")
            .unwrap()
            .into_iter()
            .map(|e| e.text())
            .collect();
        let f_partial_kept_url = page.path();

        // History back / forward.
        page.back().unwrap(); // back to /about
        page.back().unwrap(); // back to /
        let after_back_path = page.path();
        page.forward().unwrap(); // forward to /about
        let after_forward_path = page.path();

        // f-client-nav="false" performs a full load (not Frosh-Partial).
        page.goto("/").unwrap();
        page.click("#to-full").unwrap();
        let full_nav_was_partial = page.last_request().is_some_and(|r| r.is_partial);

        Report {
            after_partial_heading,
            after_partial_title,
            kept_local_state,
            kept_updated_label,
            replaced_signal,
            was_partial_request,
            feed_entries_after_append,
            f_partial_kept_url,
            after_back_path,
            after_forward_path,
            full_nav_was_partial,
        }
    }

    fn assert_report(
        Report {
            after_partial_heading,
            after_partial_title,
            kept_local_state,
            kept_updated_label,
            replaced_signal,
            was_partial_request,
            feed_entries_after_append,
            f_partial_kept_url,
            after_back_path,
            after_forward_path,
            full_nav_was_partial,
        }: Report,
    ) -> Result<(), String> {
        if !was_partial_request {
            return Err("f-client-nav link did not send Frosh-Partial".to_owned());
        }
        if after_partial_heading != "About Frosh" || after_partial_title.as_deref() != Some("About")
        {
            return Err(format!(
                "partial swap heading/title mismatch: {after_partial_heading:?}, {after_partial_title:?}"
            ));
        }
        if kept_local_state != "1" || kept_updated_label != "about-prop" {
            return Err(format!(
                "keyed island did not preserve state & update props: local={kept_local_state}, label={kept_updated_label}"
            ));
        }
        if replaced_signal != "dark" {
            return Err(format!(
                "partial response did not replace signal value: {replaced_signal}"
            ));
        }
        if feed_entries_after_append != ["first", "second"] || f_partial_kept_url != "/about" {
            return Err(format!(
                "append partial / f-partial URL mismatch: {feed_entries_after_append:?}, {f_partial_kept_url}"
            ));
        }
        if after_back_path != "/" || after_forward_path != "/about" {
            return Err(format!(
                "history navigation mismatch: back={after_back_path}, forward={after_forward_path}"
            ));
        }
        if full_nav_was_partial {
            return Err("f-client-nav=\"false\" link should not send Frosh-Partial".to_owned());
        }
        Ok(())
    }

    assert_report(produce())
}

// [spec:frosh:req:testing.browser/test]
#[test]
fn cookies_virtual_clock_expiry_redirects_and_forms() -> Result<(), String> {
    struct Report {
        who_after_login: String,
        cookie_value: Option<String>,
        who_after_expiry: String,
        multipart_contains_caption: bool,
    }

    fn produce() -> Report {
        let cx = TestAppContext::new();
        let (app, islands) = build_test_app();
        let test_app = cx.mount_app_with_islands(app, islands).unwrap();
        let mut page = test_app.open("/login").unwrap();

        page.fill("input[name=\"name\"]", "ada").unwrap();
        page.check("input[name=\"remember\"]", true).unwrap();
        page.click("#login-form button[type=\"submit\"]").unwrap();

        let who_after_login = page.find("#who").unwrap().text();
        let cookie_value = page.cookie("session");

        // Advance virtual clock past Max-Age=60 and reload -> cookie expires.
        page.advance_clock(Duration::from_secs(61));
        page.reload().unwrap();
        let who_after_expiry = page.find("#who").unwrap().text();

        // Submit multipart form.
        page.fill("input[name=\"caption\"]", "hello-mp").unwrap();
        page.submit("#mp-form").unwrap();
        let mp_body = page.find("#mp-body").unwrap().text();
        let multipart_contains_caption =
            mp_body.contains("name=\"caption\"") && mp_body.contains("hello-mp");

        Report {
            who_after_login,
            cookie_value,
            who_after_expiry,
            multipart_contains_caption,
        }
    }

    fn assert_report(
        Report {
            who_after_login,
            cookie_value,
            who_after_expiry,
            multipart_contains_caption,
        }: Report,
    ) -> Result<(), String> {
        if who_after_login != "user:ada-yes-go" {
            return Err(format!(
                "login POST + 303 redirect + cookie mismatch: {who_after_login}"
            ));
        }
        if cookie_value.as_deref() != Some("ada-yes-go") {
            return Err(format!("unexpected cookie value: {cookie_value:?}"));
        }
        if who_after_expiry != "user:" {
            return Err(format!(
                "cookie did not expire after virtual clock advance: {who_after_expiry}"
            ));
        }
        if !multipart_contains_caption {
            return Err("multipart form submission missing caption field".to_owned());
        }
        Ok(())
    }

    assert_report(produce())
}

#[derive(Clone, PartialEq)]
struct StreamCounterProps {
    shared: IslandSignal<i32>,
}

fn stream_counter(props: StreamCounterProps) -> Element {
    let mut val = props.shared.bind_signal();
    rsx! {
        button { class: "stream-btn", onclick: move |_| val += 1, "Val:{val}" }
    }
}

#[component]
fn StreamCounterSsr(shared: IslandSignal<i32>, frosh_key: String) -> Element {
    let wire = json!({ "shared": &shared });
    render_island_boundary(
        "StreamCounter",
        None,
        Some(frosh_key),
        wire,
        StreamCounterProps { shared },
        stream_counter,
    )
}

#[derive(Clone, PartialEq)]
struct StreamSlotBoxProps {
    body: Slot,
}

fn stream_slot_box(props: StreamSlotBoxProps) -> Element {
    rsx! {
        div { class: "stream-slot-box", SlotView { slot: props.body } }
    }
}

#[component]
fn StreamSlotBoxSsr(body: Slot) -> Element {
    let wire = json!({ "body": &body });
    render_island_boundary(
        "StreamSlotBox",
        None,
        None,
        wire,
        StreamSlotBoxProps { body },
        stream_slot_box,
    )
}

// [spec:frosh:req:testing.streaming/test]
#[test]
fn streaming_suspense_shell_late_islands_and_partials() -> Result<(), String> {
    struct Report {
        fallback_before_chunk: String,
        shell_after_click: String,
        chunk_applied: bool,
        late_initial_text: String,
        late_after_click: String,
        shell_synced_from_late: String,
        slot_from_shell_text: String,
        partial_stream_text: String,
    }

    fn produce() -> Report {
        let gate = Arc::new(Notify::new());
        let route_gate = Arc::clone(&gate);

        let reg = TestIslandRegistry::new();
        reg.register(
            "StreamCounter",
            |props| {
                Ok(StreamCounterProps {
                    shared: field(props, "shared")?,
                })
            },
            stream_counter,
        );
        reg.register(
            "StreamSlotBox",
            |props| {
                Ok(StreamSlotBoxProps {
                    body: field(props, "body")?,
                })
            },
            stream_slot_box,
        );

        let app = App::<()>::new()
            .get("/stream", move |ctx| {
                let gate = Arc::clone(&route_gate);
                async move {
                    ctx.render_stream(|suspense| {
                        let shared = IslandSignal::named("stream_val", 10i32);
                        let late_shared = shared.clone();
                        let shell_slot = Slot::from_element(rsx! {
                            span { class: "from-shell", "Shell slot revived" }
                        });
                        let late = suspense.boundary(
                            rsx! { span { id: "late-fallback", "Loading..." } },
                            async move {
                                gate.notified().await;
                                rsx! {
                                    section { id: "late-resolved",
                                        StreamCounterSsr {
                                            shared: late_shared,
                                            frosh_key: "late-c".to_owned(),
                                        }
                                        StreamSlotBoxSsr { body: shell_slot }
                                    }
                                }
                            },
                        );
                        rsx! {
                            Document {
                                head { title { "Stream" } }
                                body {
                                    nav { "f-client-nav": "true",
                                        a { id: "to-partial-stream", href: "/partial-stream", "f-partial": "/partial-stream", "Next" }
                                    }
                                    StreamCounterSsr { shared, frosh_key: "shell-c".to_owned() }
                                    Partial { name: "slot-area", mode: PartialMode::Replace,
                                        {late}
                                    }
                                }
                            }
                        }
                    })
                }
            })
            .get("/partial-stream", |ctx| async move {
                ctx.render_stream(|suspense| {
                    let shared = IslandSignal::named("partial_stream_val", 50i32);
                    let boundary = suspense.boundary(
                        rsx! { span { "Pending" } },
                        async move {
                            rsx! {
                                StreamCounterSsr { shared, frosh_key: "ps-c".to_owned() }
                            }
                        },
                    );
                    rsx! {
                        Document {
                            body {
                                Partial { name: "slot-area", mode: PartialMode::Replace,
                                    {boundary}
                                }
                            }
                        }
                    }
                })
            });

        let cx = TestAppContext::new();
        let test_app = cx.mount_app_with_islands(app, reg).unwrap();
        let mut page = test_app.open_streaming("/stream").unwrap();

        let fallback_before_chunk = page.find("#late-fallback").unwrap().text();
        page.click(r#"[data-frosh-key="shell-c"] button"#).unwrap();
        let shell_after_click = page
            .find(r#"[data-frosh-key="shell-c"] button"#)
            .unwrap()
            .text();

        // Release the suspense boundary and step one streamed chunk.
        gate.notify_one();
        let chunk_applied = page.next_stream_chunk().unwrap();
        page.finish_stream().unwrap();

        let late_sel = r#"[data-frosh-key="late-c"] button"#;
        let late_initial_text = page.find(late_sel).unwrap().text();
        page.click(late_sel).unwrap();
        let late_after_click = page.find(late_sel).unwrap().text();
        let shell_synced_from_late = page
            .find(r#"[data-frosh-key="shell-c"] button"#)
            .unwrap()
            .text();
        let slot_from_shell_text = page.find(".stream-slot-box .from-shell").unwrap().text();

        // Now navigate via f-client-nav + f-partial to a streamed partial route.
        page.click("#to-partial-stream").unwrap();
        let partial_stream_text = page
            .find(r#"[data-frosh-key="ps-c"] button"#)
            .unwrap()
            .text();

        Report {
            fallback_before_chunk,
            shell_after_click,
            chunk_applied,
            late_initial_text,
            late_after_click,
            shell_synced_from_late,
            slot_from_shell_text,
            partial_stream_text,
        }
    }

    fn assert_report(
        Report {
            fallback_before_chunk,
            shell_after_click,
            chunk_applied,
            late_initial_text,
            late_after_click,
            shell_synced_from_late,
            slot_from_shell_text,
            partial_stream_text,
        }: Report,
    ) -> Result<(), String> {
        if fallback_before_chunk != "Loading..." || shell_after_click != "Val:11" {
            return Err(format!(
                "shell before boundary failed: fallback={fallback_before_chunk:?}, shell={shell_after_click:?}"
            ));
        }
        if !chunk_applied {
            return Err("next_stream_chunk did not apply the resolved boundary".to_owned());
        }
        if late_initial_text != "Val:11" {
            return Err(format!(
                "late island did not pick up live shell signal: {late_initial_text:?}"
            ));
        }
        if late_after_click != "Val:12" || shell_synced_from_late != "Val:12" {
            return Err(format!(
                "late island click did not sync back to shell: late={late_after_click:?}, shell={shell_synced_from_late:?}"
            ));
        }
        if slot_from_shell_text != "Shell slot revived" {
            return Err(format!(
                "late island did not revive shell slot: {slot_from_shell_text:?}"
            ));
        }
        if partial_stream_text != "Val:50" {
            return Err(format!(
                "streamed Frosh-Partial did not swap/hydrate boundary island: {partial_stream_text:?}"
            ));
        }
        Ok(())
    }

    assert_report(produce())
}
