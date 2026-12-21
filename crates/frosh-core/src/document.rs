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
    let Some(open_pos) = html.find("<frosh-html") else {
        return html;
    };
    const OPEN: &str = "<frosh-html";
    const CLOSE: &str = "</frosh-html>";
    let mut out = String::with_capacity(html.len() + 16);
    out.push_str(&html[..open_pos]);
    out.push_str("<!DOCTYPE html><html");
    let mut pos = open_pos + OPEN.len();
    while let Some(rel_close) = html[pos..].find(CLOSE) {
        let close_pos = pos + rel_close;
        out.push_str(&html[pos..close_pos]);
        out.push_str("</html>");
        pos = close_pos + CLOSE.len();
    }
    out.push_str(&html[pos..]);
    out
}
