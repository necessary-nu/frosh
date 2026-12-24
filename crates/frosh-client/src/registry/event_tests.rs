use std::cell::RefCell;

use dioxus::prelude::*;
use frosh_core::{Slot, SlotView};
use serde_json::json;
use wasm_bindgen::JsCast;
use wasm_bindgen_test::wasm_bindgen_test as test;

use super::{
    ISLANDS, IslandRegistry, hydrate_root_with_json, install_global_registry, mount_id_of,
    resume_after_panic,
};
use crate::own_markup::{find_all, set_server_html};

#[derive(Clone, PartialEq)]
struct DummyProps;

thread_local! {
    static CLICKS: RefCell<Vec<&'static str>> = const { RefCell::new(Vec::new()) };
}

/// Hide what giving up an island takes from it, if that is a form. The first two
/// are properties that an island must not get.
const FIELDS: [&str; 6] = [
    "__froshCleanup",
    "__froshMountId",
    "closest",
    "querySelectorAll",
    "removeAttribute",
    "setAttribute",
];

fn clickable(name: &'static str) -> Element {
    let log = move |_: MouseEvent| CLICKS.with(|cell| cell.borrow_mut().push(name));
    rsx! {
        for name in FIELDS {
            input { name }
        }
        button { r#type: "button", onclick: log, onmouseenter: log, "Press" }
        SlotView { slot: Slot::placeholder(0) }
    }
}

fn clickable_html(tag: &str, name: &str, id: usize, slot: &str) -> String {
    let fields = FIELDS.map(|name| format!("<input name=\"{name}\">"));
    format!(
        "<{tag} data-frosh-island=\"{name}\" data-frosh-id=\"{id}\">{}\
         <button type=\"button\">Press</button>\
         <div style=\"display:contents\" data-frosh-slot-target=\"0\">{slot}</div></{tag}>",
        fields.concat()
    )
}

fn outer_island(_props: DummyProps) -> Element {
    clickable("outer")
}

fn inner_island(_props: DummyProps) -> Element {
    clickable("inner")
}

/// Islands render in a later task, so this waits for one.
async fn mount(
    html: &str,
    names: &[&str],
    register: impl FnOnce(&IslandRegistry),
) -> web_sys::Element {
    let reg = IslandRegistry::default();
    register(&reg);
    install_global_registry(reg);
    let document = web_sys::window().unwrap().document().unwrap();
    let region = document.create_element("div").unwrap();
    set_server_html(&region, html);
    document.body().unwrap().append_child(&region).unwrap();
    let islands = names.iter().enumerate();
    let islands: Vec<_> = islands
        .map(|(id, name)| json!({ "id": id, "name": name, "props": {} }))
        .collect();
    let state = json!({ "islands": islands }).to_string();
    hydrate_root_with_json(&region, &state.into()).unwrap();
    next_task().await;
    region
}

async fn next_task() {
    let next_task = web_sys::js_sys::Promise::new(&mut |resolve, _| {
        let window = web_sys::window().unwrap();
        window.set_timeout_with_callback(&resolve).expect("a timer");
    });
    wasm_bindgen_futures::JsFuture::from(next_task)
        .await
        .unwrap();
}

fn use_button(island: &web_sys::Element) -> Vec<&'static str> {
    let button = find_all(island, "button").item(0).unwrap();
    let button: web_sys::HtmlElement = button.unchecked_into();
    button.click();
    // Dioxus listens on the button itself for an event that does not bubble.
    let enter = web_sys::MouseEvent::new("mouseenter").unwrap();
    button.dispatch_event(&enter).unwrap();
    CLICKS.take()
}

// [spec:frosh:req:islands.slot-events+1/test]
// [spec:frosh:req:islands.restart/test]
#[test]
async fn an_island_that_breaks_starts_again() -> Result<(), String> {
    struct Run {
        handled: Vec<&'static str>,
        handled_in_slot: Vec<&'static str>,
        html: String,
    }

    struct Report {
        /// Before the island breaks, and after each time it has.
        runs: Vec<Run>,
    }

    /// They only tell Dioxus where its handlers are.
    fn without_ids(html: String) -> String {
        let mut parts = html.split(" data-dioxus-id=\"");
        let first = parts.next().unwrap_or_default().to_owned();
        parts.fold(first, |html, part| html + part.split_once('"').unwrap().1)
    }

    async fn produce() -> Report {
        let inner = clickable_html("div", "Inner", 1, "");
        let html = clickable_html("form", "Outer", 0, &inner);
        let region = mount(&html, &["Outer", "Inner"], |reg| {
            reg.register("Outer", |_| Ok(DummyProps), outer_island);
            reg.register("Inner", |_| Ok(DummyProps), inner_island);
        })
        .await;
        let outer = region.first_element_child().unwrap();
        let inner = region.query_selector("div[data-frosh-island]");
        let inner = inner.unwrap().unwrap();
        let mut runs = Vec::new();
        for _ in 0..=super::MOST_RESTARTS + 1 {
            runs.push(Run {
                handled: use_button(&outer),
                handled_in_slot: use_button(&inner),
                html: without_ids(outer.inner_html()),
            });
            if let Some(id) = mount_id_of(&outer) {
                ISLANDS.with_borrow(|islands| {
                    islands
                        .get(&id)
                        .inspect(|island| island.has_panicked.set(true));
                });
            }
            resume_after_panic();
            next_task().await;
        }
        Report { runs }
    }

    fn assert_report(Report { runs }: Report) -> Result<(), String> {
        let Some((last, working)) = runs.split_last() else {
            return Err("the island never ran".to_owned());
        };
        for (breaks, run) in working.iter().enumerate() {
            if run.handled != ["outer", "outer"] {
                return Err(format!(
                    "after {breaks} breaks it handled {:?}",
                    run.handled
                ));
            }
        }
        if !last.handled.is_empty() {
            return Err(format!("an ended island handled {:?}", last.handled));
        }
        for (breaks, run) in runs.iter().enumerate() {
            if run.handled_in_slot != ["inner", "inner"] {
                let handled = &run.handled_in_slot;
                return Err(format!(
                    "after {breaks} breaks its slot handled {handled:?}"
                ));
            }
            if run.html != runs[0].html {
                let first = &runs[0].html;
                return Err(format!("it showed {first}\nand then {}", run.html));
            }
        }
        Ok(())
    }

    assert_report(produce().await)
}

// [spec:frosh:req:security.event-ids/test]
#[test]
async fn html_from_users_runs_no_handlers_of_others() -> Result<(), String> {
    struct Report {
        handled: Vec<Vec<&'static str>>,
    }

    fn user_html() -> String {
        let forged = (0..8).map(|id| format!("<b data-dioxus-id=\"{id}\">x</b>"));
        forged.collect()
    }

    fn comment_island(_props: DummyProps) -> Element {
        let log = |name| move |_: MouseEvent| CLICKS.with(|cell| cell.borrow_mut().push(name));
        rsx! {
            div { onclick: log("around"),
                button { onclick: log("beside"), "Delete" }
                p { dangerous_inner_html: user_html() }
            }
        }
    }

    async fn produce() -> Report {
        let html = format!(
            "<div data-frosh-island=\"Comment\" data-frosh-id=\"0\"><div><button>Delete\
             </button><p>{}</p></div></div>",
            user_html()
        );
        let region = mount(&html, &["Comment"], |reg| {
            reg.register("Comment", |_| Ok(DummyProps), comment_island);
        })
        .await;
        let forged = region.query_selector_all("b").unwrap();
        let click = |index| {
            let element = forged.item(index).unwrap();
            element.unchecked_into::<web_sys::HtmlElement>().click();
            CLICKS.take()
        };
        Report {
            handled: (0..forged.length()).map(click).collect(),
        }
    }

    fn assert_report(Report { handled }: Report) -> Result<(), String> {
        if handled.len() != 8 || handled.iter().any(|names| names != &["around"]) {
            return Err(format!("clicks on a user's HTML ran {handled:?}"));
        }
        Ok(())
    }

    assert_report(produce().await)
}

// [spec:frosh:req:islands.hydration-isolation/test]
#[test]
async fn an_island_with_other_html_is_given_up() -> Result<(), String> {
    struct Report {
        marks: Vec<Option<String>>,
        html: String,
        handled: Vec<&'static str>,
    }

    async fn produce() -> Report {
        let broken = "<div data-frosh-island=\"Broken\" data-frosh-id=\"0\"><b>server</b></div>";
        let html = broken.to_owned() + &clickable_html("div", "Inner", 1, "");
        let region = mount(&html, &["Broken", "Inner"], |reg| {
            reg.register("Broken", |_| Ok(DummyProps), outer_island);
            reg.register("Inner", |_| Ok(DummyProps), inner_island);
        })
        .await;
        let broken = region.first_element_child().unwrap();
        let sound = region.last_element_child().unwrap();
        Report {
            marks: [&broken, &sound]
                .map(|island| island.get_attribute("data-frosh-hydrated"))
                .to_vec(),
            html: broken.inner_html(),
            handled: use_button(&sound),
        }
    }

    fn assert_report(
        Report {
            marks,
            html,
            handled,
        }: Report,
    ) -> Result<(), String> {
        let marks: Vec<_> = marks.iter().map(Option::as_deref).collect();
        if marks != [Some("failed"), Some("1")] || html != "<b>server</b>" {
            return Err(format!("marked {marks:?}, and the HTML is {html}"));
        }
        if handled != ["inner", "inner"] {
            return Err(format!("the island after it handled {handled:?}"));
        }
        Ok(())
    }

    assert_report(produce().await)
}
