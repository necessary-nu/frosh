use frosh::prelude::*;

#[island]
pub fn UnreadTitle(name: String) -> Element {
    let mut unread = use_signal(|| 0);
    rsx! {
        Head {
            title { "({unread}) {name}" }
            meta { name: "unread", content: "{unread} > \"><img class='injected'>" }
            if unread() > 1 {
                meta { name: "many-unread", content: "yes" }
            }
            style { ".unread {{ font-weight: bold }}" }
        }
        button { class: "unread", onclick: move |_| unread += 1, "Unread: {unread}" }
    }
}

#[island]
pub fn PanelTitle() -> Element {
    let mut open = use_signal(|| false);
    rsx! {
        button { onclick: move |_| open.toggle(), "Panel" }
        if open() {
            Head { title { "Panel" } }
        }
    }
}

/// Learns the visitor's theme in the browser, after the server guessed one.
#[island]
pub fn ThemeSheet() -> Element {
    let mut theme = use_signal(|| "light");
    let mut is_shown = use_signal(|| true);
    use_effect(move || theme.set("dark"));
    rsx! {
        if is_shown() {
            Head { style { ":root {{ color-scheme: {theme} }}" } }
        }
        button { onclick: move |_| is_shown.toggle(), "Theme" }
    }
}

#[island]
pub fn HeadScript(nonce: String) -> Element {
    rsx! {
        Head {
            script { nonce: nonce.clone(), "(window.ran ??= []).push('island');" }
            script { nonce, src: "/lab/ran.js?name=island+left&after=300" }
        }
    }
}

/// These hide what the form has from the DOM.
const FIELDS: [&str; 9] = [
    "cloneNode",
    "getAttribute",
    "isEqualNode",
    "localName",
    "nonce",
    "parentNode",
    "remove",
    "removeAttribute",
    "tagName",
];

/// Puts a form in the head. Only a script can do that: a browser that reads one
/// in a page ends the head there.
#[island]
pub fn HeadForm() -> Element {
    let mut is_hydrated = use_signal(|| false);
    use_effect(move || is_hydrated.set(true));
    rsx! {
        if is_hydrated() {
            Head {
                form {
                    for name in FIELDS {
                        input { name }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
#[cfg(server)]
mod tests {
    use super::*;

    #[test]
    fn head_islands_put_their_title_in_the_head() -> Result<(), String> {
        struct Report {
            page: String,
        }

        fn produce() -> Report {
            let page = frosh::island::collect_islands(|| {
                let unread = UnreadTitle(UnreadTitleProps {
                    name: "Inbox".to_owned(),
                    frosh_key: None,
                });
                let panel = PanelTitle(PanelTitleProps { frosh_key: None });
                frosh::render_element(rsx! { {unread} {panel} })
            });
            let html = format!("<head></head>{}", page.html);
            Report {
                page: frosh::inject_head_into_document(html, page.head),
            }
        }

        fn assert_report(Report { page }: Report) -> Result<(), String> {
            let head = "<head><!--frosh-island-head--><title>(0) Inbox</title>";
            if !page.starts_with(head) || page.contains("Panel</title>") {
                return Err(format!("the head should name the inbox: {page}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    #[test]
    fn head_form_waits_for_the_browser() -> Result<(), String> {
        struct Report {
            html: String,
            in_head: usize,
        }

        fn produce() -> Report {
            let page = frosh::island::collect_islands(|| {
                let form = HeadForm(HeadFormProps { frosh_key: None });
                frosh::render_element(form)
            });
            Report {
                html: page.html,
                in_head: page.head.len(),
            }
        }

        fn assert_report(Report { html, in_head }: Report) -> Result<(), String> {
            if in_head != 0 || html.contains("<form") {
                return Err(format!("a browser would end the head at it: {html}"));
            }
            if !html.contains("data-frosh-island=\"HeadForm\"") {
                return Err(format!("no island to put it there: {html}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    #[test]
    fn head_script_tells_whose_it_is() -> Result<(), String> {
        struct Report {
            page: String,
        }

        fn produce() -> Report {
            let page = frosh::island::collect_islands(|| {
                let nonce = "n1".to_owned();
                let props = HeadScriptProps {
                    nonce,
                    frosh_key: None,
                };
                frosh::render_element(HeadScript(props))
            });
            let html = format!("<head></head>{}", page.html);
            Report {
                page: frosh::inject_head_into_document(html, page.head),
            }
        }

        fn assert_report(Report { page }: Report) -> Result<(), String> {
            let head = "<head><!--frosh-island-head--><script nonce=\"n1\">(window.ran";
            if !page.starts_with(head) {
                return Err(format!("expected {head} in {page}"));
            }
            let file = "<!--frosh-island-head--><script src=\"/lab/ran.js?";
            if !page.contains(file) {
                return Err(format!("expected {file} in {page}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    #[test]
    fn theme_sheets_share_one_element() -> Result<(), String> {
        struct Report {
            page: String,
        }

        fn produce() -> Report {
            let page = frosh::island::collect_islands(|| {
                let sheets = [(); 2].map(|()| ThemeSheet(ThemeSheetProps { frosh_key: None }));
                frosh::render_element(rsx! {
                    for sheet in sheets {
                        {sheet}
                    }
                })
            });
            let html = format!("<head></head>{}", page.html);
            Report {
                page: frosh::inject_head_into_document(html, page.head),
            }
        }

        fn assert_report(Report { page }: Report) -> Result<(), String> {
            let head =
                "<head><!--frosh-island-head--><style>:root { color-scheme: light }</style></head>";
            if !page.starts_with(head) {
                return Err(format!("expected {head} in {page}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
