use std::cell::RefCell;
use std::rc::Rc;

use dioxus::dioxus_vdom::VirtualDom;
use dioxus::html::PlatformEventData;
use dioxus::prelude::*;
use keyboard_types::{Code, Key, Modifiers};

use super::TestDocument;
use super::events::{
    HeadlessFocusData, HeadlessFormData, HeadlessKeyboardData, HeadlessMouseData,
    dispatch_dom_event, event_bubbles,
};
use super::mutations::IslandMutationState;

// [spec:frosh:req:testing.dom/test]
#[test]
fn html5_parsing_and_css_selector_queries() -> Result<(), String> {
    struct Report {
        title: Option<String>,
        button_text: Option<String>,
        item_count: usize,
        template_inner: Option<String>,
        has_void_input: bool,
        attr_match: Option<String>,
        disabled_count: usize,
        focused_matches: bool,
        nth_child_text: Option<String>,
    }

    fn produce() -> Report {
        let html = r#"<!DOCTYPE html>
<html>
  <head><title>Frosh Test</title></head>
  <body>
    <main id="app">
      <!--frosh-partial:body:replace-->
      <ul class="list">
        <li data-kind="fruit">Apple</li>
        <li data-kind="veg">Carrot</li>
      </ul>
      <input type="checkbox" name="agree" checked>
      <input type="text" name="note" disabled>
      <button class="cta primary">Click me</button>
      <template data-frosh-slot="0"><span class="slotted">Hi</span></template>
      <!--/frosh-partial-->
    </main>
  </body>
</html>"#;
        let doc = TestDocument::parse_html(html);
        let btn = doc.query("main#app > button.cta.primary").ok().flatten();
        if let Some(id) = btn {
            doc.set_focused(Some(id));
        }
        Report {
            title: doc.title(),
            button_text: btn.map(|id| doc.text_content(id)),
            item_count: doc.query_all("ul.list > li").map(|v| v.len()).unwrap_or(0),
            template_inner: doc
                .query("template[data-frosh-slot=\"0\"]")
                .ok()
                .flatten()
                .map(|id| doc.inner_html(id)),
            has_void_input: doc
                .query("input[type=\"checkbox\"]:checked")
                .ok()
                .flatten()
                .is_some(),
            attr_match: doc
                .query("li[data-kind^=\"fr\"]")
                .ok()
                .flatten()
                .map(|id| doc.text_content(id)),
            disabled_count: doc
                .query_all("input:disabled")
                .map(|v| v.len())
                .unwrap_or(0),
            focused_matches: btn.is_some_and(|id| doc.matches(id, "button:focus").unwrap_or(false)),
            nth_child_text: doc
                .query("ul.list > li:nth-child(2)")
                .ok()
                .flatten()
                .map(|id| doc.text_content(id)),
        }
    }

    fn assert_report(
        Report {
            title,
            button_text,
            item_count,
            template_inner,
            has_void_input,
            attr_match,
            disabled_count,
            focused_matches,
            nth_child_text,
        }: Report,
    ) -> Result<(), String> {
        if title.as_deref() != Some("Frosh Test") {
            return Err(format!("unexpected title: {title:?}"));
        }
        if button_text.as_deref() != Some("Click me") {
            return Err(format!("unexpected button text: {button_text:?}"));
        }
        if item_count != 2 {
            return Err(format!("expected 2 list items, got {item_count}"));
        }
        if template_inner.as_deref() != Some("<span class=\"slotted\">Hi</span>") {
            return Err(format!(
                "unexpected template inner_html: {template_inner:?}"
            ));
        }
        if !has_void_input {
            return Err("checkbox :checked selector did not match".to_owned());
        }
        if attr_match.as_deref() != Some("Apple") {
            return Err(format!("unexpected prefix attr match: {attr_match:?}"));
        }
        if disabled_count != 1 {
            return Err(format!("expected 1 disabled input, got {disabled_count}"));
        }
        if !focused_matches {
            return Err(":focus pseudo-class did not match focused button".to_owned());
        }
        if nth_child_text.as_deref() != Some("Carrot") {
            return Err(format!("unexpected nth-child match: {nth_child_text:?}"));
        }
        Ok(())
    }

    assert_report(produce())
}

// [spec:frosh:req:testing.dom/test]
#[test]
fn write_mutations_and_event_bubbling_prevent_default() -> Result<(), String> {
    struct Report {
        initial_text: String,
        after_click: String,
        after_input: String,
        after_key: String,
        outer_clicks_before_stop: usize,
        outer_clicks_after_stop: usize,
        default_prevented: bool,
        focus_bubbles: bool,
        focus_hit_outer: bool,
    }

    fn produce() -> Report {
        let doc = TestDocument::parse_html(
            "<!DOCTYPE html><html><body><div id=\"root\"></div></body></html>",
        );
        let root = doc.query("#root").unwrap().unwrap();
        let outer_clicks = Rc::new(RefCell::new(0usize));
        let outer_focus = Rc::new(RefCell::new(false));
        let stop_next = Rc::new(RefCell::new(false));

        #[derive(Clone, PartialEq)]
        struct EventProbe {
            outer_clicks: Rc<RefCell<usize>>,
            outer_focus: Rc<RefCell<bool>>,
            stop_next: Rc<RefCell<bool>>,
        }

        let probe = EventProbe {
            outer_clicks: Rc::clone(&outer_clicks),
            outer_focus: Rc::clone(&outer_focus),
            stop_next: Rc::clone(&stop_next),
        };

        let mut vdom = VirtualDom::new_with_props(
            |probe: EventProbe| {
                let outer_clicks = probe.outer_clicks;
                let outer_focus = probe.outer_focus;
                let stop_next = probe.stop_next;
                let mut count = use_signal(|| 0i32);
                let mut text = use_signal(|| "init".to_owned());
                let mut last_key = use_signal(String::new);
                rsx! {
                    div {
                        class: "outer",
                        onclick: move |_| {
                            *outer_clicks.borrow_mut() += 1;
                        },
                        onfocus: move |_| {
                            *outer_focus.borrow_mut() = true;
                        },
                        button {
                            class: "inc",
                            onclick: move |evt| {
                                count += 1;
                                evt.prevent_default();
                                if *stop_next.borrow() {
                                    evt.stop_propagation();
                                }
                            },
                            "Count: {count}"
                        }
                        input {
                            class: "field",
                            value: "{text}",
                            oninput: move |evt| text.set(evt.value()),
                            onkeydown: move |evt| last_key.set(evt.key().to_string()),
                        }
                        span { class: "echo", "{text}|{last_key}" }
                    }
                }
            },
            probe,
        );

        let mut state = IslandMutationState::new(1, root);
        vdom.rebuild(&mut state.writer(&doc));

        let initial_text = doc
            .query("button.inc")
            .unwrap()
            .map(|id| doc.text_content(id))
            .unwrap_or_default();

        let btn = doc.query("button.inc").unwrap().unwrap();
        let outcome = dispatch_dom_event(
            &doc,
            btn,
            "click",
            PlatformEventData::new(Box::new(HeadlessMouseData::default())),
            true,
            |binding, event| {
                vdom.runtime().handle_event(
                    &binding.event,
                    event.clone().into_any(),
                    binding.element_id,
                );
            },
        );
        vdom.render_immediate(&mut state.writer(&doc));
        let after_click = doc.text_content(doc.query("button.inc").unwrap().unwrap());
        let outer_clicks_before_stop = *outer_clicks.borrow();

        *stop_next.borrow_mut() = true;
        dispatch_dom_event(
            &doc,
            btn,
            "click",
            PlatformEventData::new(Box::new(HeadlessMouseData::default())),
            true,
            |binding, event| {
                vdom.runtime().handle_event(
                    &binding.event,
                    event.clone().into_any(),
                    binding.element_id,
                );
            },
        );
        vdom.render_immediate(&mut state.writer(&doc));
        let outer_clicks_after_stop = *outer_clicks.borrow();

        let input = doc.query("input.field").unwrap().unwrap();
        doc.set_value(input, "typed");
        dispatch_dom_event(
            &doc,
            input,
            "input",
            PlatformEventData::new(Box::new(HeadlessFormData {
                value: "typed".to_owned(),
                values: Vec::new(),
            })),
            true,
            |binding, event| {
                vdom.runtime().handle_event(
                    &binding.event,
                    event.clone().into_any(),
                    binding.element_id,
                );
            },
        );
        vdom.render_immediate(&mut state.writer(&doc));
        let after_input = doc.text_content(doc.query("span.echo").unwrap().unwrap());

        dispatch_dom_event(
            &doc,
            input,
            "keydown",
            PlatformEventData::new(Box::new(HeadlessKeyboardData {
                key: Key::Character("Enter".to_owned()),
                code: Code::Enter,
                modifiers: Modifiers::empty(),
                ..Default::default()
            })),
            true,
            |binding, event| {
                vdom.runtime().handle_event(
                    &binding.event,
                    event.clone().into_any(),
                    binding.element_id,
                );
            },
        );
        vdom.render_immediate(&mut state.writer(&doc));
        let after_key = doc.text_content(doc.query("span.echo").unwrap().unwrap());

        let focus_bubbles = event_bubbles("focus");
        dispatch_dom_event(
            &doc,
            input,
            "focus",
            PlatformEventData::new(Box::new(HeadlessFocusData)),
            focus_bubbles,
            |binding, event| {
                vdom.runtime().handle_event(
                    &binding.event,
                    event.clone().into_any(),
                    binding.element_id,
                );
            },
        );

        Report {
            initial_text,
            after_click,
            after_input,
            after_key,
            outer_clicks_before_stop,
            outer_clicks_after_stop,
            default_prevented: outcome.default_prevented,
            focus_bubbles,
            focus_hit_outer: *outer_focus.borrow(),
        }
    }

    fn assert_report(
        Report {
            initial_text,
            after_click,
            after_input,
            after_key,
            outer_clicks_before_stop,
            outer_clicks_after_stop,
            default_prevented,
            focus_bubbles,
            focus_hit_outer,
        }: Report,
    ) -> Result<(), String> {
        if initial_text != "Count: 0" {
            return Err(format!("unexpected initial button text: {initial_text}"));
        }
        if after_click != "Count: 1" {
            return Err(format!("unexpected post-click button text: {after_click}"));
        }
        if !default_prevented {
            return Err("prevent_default was not observed on EventOutcome".to_owned());
        }
        if outer_clicks_before_stop != 1 || outer_clicks_after_stop != 1 {
            return Err(format!(
                "bubbling / stop_propagation mismatch: before={outer_clicks_before_stop}, after={outer_clicks_after_stop}"
            ));
        }
        if after_input != "typed|" {
            return Err(format!("unexpected echo after input: {after_input}"));
        }
        if after_key != "typed|Enter" {
            return Err(format!("unexpected echo after keydown: {after_key}"));
        }
        if focus_bubbles || focus_hit_outer {
            return Err("focus event must not bubble to outer element".to_owned());
        }
        Ok(())
    }

    assert_report(produce())
}

#[test]
fn dom_tree_edits_fragments_and_form_values() -> Result<(), String> {
    let doc = TestDocument::parse_html(
        r#"<!DOCTYPE html><html><body>
            <div id="box"><p id="mid">B</p></div>
            <textarea id="ta">initial text</textarea>
            <select id="sel">
                <option value="a">Alpha</option>
                <option value="b" selected>Beta</option>
            </select>
            <input id="chk" type="checkbox">
        </body></html>"#,
    );
    let mid = doc.query("#mid").unwrap().unwrap();
    let before = doc.create_element("p");
    doc.append_child(before, doc.create_text("A"));
    doc.insert_before(mid, before);

    let after = doc.create_element("p");
    doc.append_child(after, doc.create_text("C"));
    doc.insert_after(mid, after);

    let box_node = doc.query("#box").unwrap().unwrap();
    if doc.text_content(box_node) != "ABC" {
        return Err(format!(
            "unexpected text after inserts: {}",
            doc.text_content(box_node)
        ));
    }

    let frag = doc.parse_fragment("div", "<span>X</span><em>Y</em>");
    doc.replace_with(mid, &frag);
    if doc.inner_html(box_node) != "<p>A</p><span>X</span><em>Y</em><p>C</p>" {
        return Err(format!(
            "unexpected inner_html: {}",
            doc.inner_html(box_node)
        ));
    }

    let ta = doc.query("#ta").unwrap().unwrap();
    let sel = doc.query("#sel").unwrap().unwrap();
    let chk = doc.query("#chk").unwrap().unwrap();
    if doc.value(ta) != "initial text" || doc.value(sel) != "b" || doc.is_checked(chk) {
        return Err("initial form values did not match parsed HTML".to_owned());
    }
    doc.set_value(ta, "updated");
    doc.set_value(sel, "a");
    doc.set_checked(chk, true);
    if doc.value(ta) != "updated" || doc.value(sel) != "a" || !doc.is_checked(chk) {
        return Err("live form overrides did not stick".to_owned());
    }
    Ok(())
}

#[test]
fn mutations_handle_dangerous_inner_html_and_styles() -> Result<(), String> {
    let doc = TestDocument::parse_html(
        "<!DOCTYPE html><html><body><div id=\"root\"></div></body></html>",
    );
    let root = doc.query("#root").unwrap().unwrap();
    let mut vdom = VirtualDom::new(|| {
        let mut raw = use_signal(|| "<b>bold</b>".to_owned());
        rsx! {
            div {
                id: "styled",
                color: "red",
                background_color: "blue",
                dangerous_inner_html: "{raw}",
                onclick: move |_| raw.set("<i>italic</i>".to_owned()),
            }
        }
    });
    let mut state = IslandMutationState::new(1, root);
    vdom.rebuild(&mut state.writer(&doc));

    let styled = doc.query("#styled").unwrap().unwrap();
    let style = doc.attr(styled, "style").unwrap_or_default();
    if !style.contains("color:red") || !style.contains("background-color:blue") {
        return Err(format!("missing style attributes: {style}"));
    }
    if doc.query("#styled > b").unwrap().is_none() {
        return Err("dangerous_inner_html did not parse <b>".to_owned());
    }

    dispatch_dom_event(
        &doc,
        styled,
        "click",
        PlatformEventData::new(Box::new(HeadlessMouseData::default())),
        true,
        |binding, event| {
            vdom.runtime().handle_event(
                &binding.event,
                event.clone().into_any(),
                binding.element_id,
            );
        },
    );
    vdom.render_immediate(&mut state.writer(&doc));
    if doc.query("#styled > i").unwrap().is_none() || doc.query("#styled > b").unwrap().is_some() {
        return Err(format!(
            "dangerous_inner_html did not update: {}",
            doc.inner_html(styled)
        ));
    }
    Ok(())
}

#[test]
fn serialization_cloning_and_connectivity_roundtrip() -> Result<(), String> {
    let doc = TestDocument::parse_html(
        r#"<!DOCTYPE html><html><head><title>A &amp; B</title></head><body><div id="src" data-q="&quot;hi&quot;"><span>1 &lt; 2</span><br></div></body></html>"#,
    );
    let src = doc.query("#src").unwrap().unwrap();
    if !doc.is_connected(src) {
        return Err("parsed node must be connected".to_owned());
    }
    let cloned = doc.clone_subtree(src);
    if doc.is_connected(cloned) {
        return Err("cloned node must start detached".to_owned());
    }
    let body = doc.body().unwrap();
    doc.append_child(body, cloned);
    if !doc.is_connected(cloned) {
        return Err("appended clone must be connected".to_owned());
    }
    let html = doc.to_html();
    if !html.contains("<!DOCTYPE html>") || !html.contains("1 &lt; 2") || !html.contains("<br>") {
        return Err(format!("unexpected serialized HTML: {html}"));
    }
    doc.remove(cloned);
    if doc.is_connected(cloned) {
        return Err("removed node must be disconnected".to_owned());
    }
    Ok(())
}
