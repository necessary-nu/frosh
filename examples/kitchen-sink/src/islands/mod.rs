use frosh::prelude::*;
use frosh::serde_json::Value;

pub mod failures;
pub mod head;
pub mod kept;
pub mod slots;

#[island]
pub fn Counter(initial: i32) -> Element {
    let mut count = use_signal(|| initial);
    rsx! {
        div { class: "counter",
            button { onclick: move |_| count += 1, "Count: {count}" }
        }
    }
}

#[island]
pub fn RecordId(id: u64) -> Element {
    let mut shown = use_signal(|| false);
    rsx! {
        button { onclick: move |_| shown.set(true),
            if shown() { "Record {id}" } else { "Show id" }
        }
    }
}

#[island(wrapper = "tbody")]
pub fn TableRows(label: String) -> Element {
    rsx! {
        tr { td { "{label}" } }
    }
}

/// A form around its own fields, whose names hide what it has from the DOM.
#[island(wrapper = "form")]
pub fn Signup(seats: i32) -> Element {
    let mut taken = use_signal(|| 0);
    let hidden = [
        "__froshCleanup",
        "__froshMountId",
        "addEventListener",
        "childNodes",
        "contains",
        "firstChild",
        "getAttribute",
        "hasAttribute",
        "insertBefore",
        "isConnected",
        "matches",
        "nextSibling",
        "nodeType",
        "parentNode",
        "querySelectorAll",
        "removeAttribute",
        "setAttribute",
    ];
    rsx! {
        for name in hidden {
            input { r#type: "hidden", name }
        }
        textarea { name: "remarks", value: "none" }
        button { r#type: "button", onclick: move |_| taken += 1, "{taken} of {seats} seats" }
    }
}

#[island]
pub fn OuterCard(title: String, start: i32) -> Element {
    rsx! {
        section { class: "outer-card",
            h3 { "{title}" }
            Counter { initial: start }
        }
    }
}

#[island]
pub fn SlotShell(heading: String, body: Slot) -> Element {
    rsx! {
        article { class: "slot-shell",
            h3 { "{heading}" }
            SlotView { slot: body }
        }
    }
}

#[island]
pub fn SignalDisplay(shared: IslandSignal<i32>, tags: IslandSignal<Vec<String>>) -> Element {
    let val = shared.bind_signal();
    let show = IslandSignal::named("ks_visible", val() > 0);
    rsx! {
        div { class: "signal-display",
            span { "Shared: {val}" }
            If { when: show,
                strong { "positive" }
            }
            ul {
                Each {
                    items: tags,
                    render: |tag: String| rsx! { li { "{tag}" } },
                }
            }
        }
    }
}

#[island]
pub fn CommentThread(comment: Value, thread: IslandSignal<Value>) -> Element {
    let mut thread = thread.bind_signal();
    rsx! {
        button { onclick: move |_| thread.write()["edited"] = "Rust".into(),
            "{comment} {thread.read()[\"comment\"]} {thread.read()[\"edited\"]}"
        }
    }
}

#[island]
pub fn SignalTrigger(shared: IslandSignal<i32>) -> Element {
    let mut val = shared.bind_signal();
    rsx! {
        button { onclick: move |_| val += 1, "Bump ({val})" }
    }
}

#[cfg(all(test, server))]
mod tests {
    use frosh::prelude::*;

    use super::{CommentThread, CommentThreadProps, RecordId, RecordIdProps, Signup, SignupProps};

    #[test]
    fn record_id_serializes_beyond_double_precision() -> Result<(), String> {
        struct Report {
            html: String,
            props: String,
        }

        fn produce() -> Report {
            let props = RecordIdProps {
                id: (1 << 53) + 1,
                frosh_key: None,
            };
            let page = frosh::island::collect_islands(|| render_element(RecordId(props)));
            Report {
                html: page.html,
                props: page.state.islands[0].props.to_string(),
            }
        }

        fn assert_report(Report { html, props }: Report) -> Result<(), String> {
            if props != r#"{"id":9007199254740993}"# {
                return Err(format!("the id lost its precision: {props}"));
            }
            if !html.contains("Show id") {
                return Err(format!("the id shows before its button is pressed: {html}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:partials.form-field-names+2/test]
    #[test]
    fn a_signup_is_a_form_with_hiding_fields() -> Result<(), String> {
        struct Report {
            html: String,
        }

        fn produce() -> Report {
            let props = SignupProps {
                seats: 9,
                frosh_key: None,
            };
            let page = frosh::island::collect_islands(|| render_element(Signup(props)));
            Report { html: page.html }
        }

        fn assert_report(Report { html }: Report) -> Result<(), String> {
            for part in [
                "<form ",
                "name=\"__froshCleanup\"",
                "name=\"__froshMountId\"",
                "name=\"getAttribute\"",
                "0 of 9 seats</button></form>",
            ] {
                if !html.contains(part) {
                    return Err(format!("the form has no {part}: {html}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:islands.signal-references+1/test]
    #[test]
    fn comment_thread_shows_a_look_alike_as_data() -> Result<(), String> {
        struct Report {
            html: String,
            props: String,
        }

        fn produce() -> Report {
            let comment = frosh::serde_json::json!({ "$frosh_signal": "count" });
            let thread = frosh::serde_json::json!({ "comment": comment });
            let props = CommentThreadProps {
                comment,
                thread: IslandSignal::named("thread", thread),
                frosh_key: None,
            };
            let page = frosh::island::collect_islands(|| render_element(CommentThread(props)));
            Report {
                html: page.html,
                props: page.state.islands[0].props["comment"].to_string(),
            }
        }

        fn assert_report(Report { html, props }: Report) -> Result<(), String> {
            if props != r#"{"$$frosh_signal":"count"}"# {
                return Err(format!("the comment reads as a signal: {props}"));
            }
            if html.matches("$frosh_signal").count() != 2 {
                return Err(format!("the comment is not shown as written: {html}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
