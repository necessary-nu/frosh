use dioxus::prelude::*;

// [spec:frosh:req:ssr.context-layouts]
#[component]
pub fn Document(
    #[props(into, default)] lang: Option<String>,
    #[props(into, default)] dir: Option<String>,
    #[props(into, default)] class: Option<String>,
    children: Element,
) -> Element {
    rsx! {
        frosh-html {
            lang: lang,
            dir: dir,
            class: class,
            {children}
        }
    }
}

pub fn unwrap_document_element(html: String) -> String {
    if !html.contains("<frosh-html") {
        return html;
    }
    html.replacen("<frosh-html", "<!DOCTYPE html><html", 1)
        .replace("</frosh-html>", "</html>")
}
