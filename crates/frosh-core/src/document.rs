use dioxus::prelude::*;

// [spec:frosh:req:ssr.context-layouts]
#[component]
pub fn Document(
    #[props(into, default)] lang: Option<String>,
    #[props(into, default)] dir: Option<String>,
    #[props(into, default)] class: Option<String>,
    children: Element,
) -> Element {
    #[cfg(not(target_arch = "wasm32"))]
    {
        use crate::markers::Marker;
        rsx! {
            Marker { name: "document", lang, dir, class }
            {children}
            Marker { name: "/document" }
        }
    }

    #[cfg(target_arch = "wasm32")]
    {
        let _ = (lang, dir, class);
        children
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use dioxus::prelude::*;

    use super::{Document, DocumentProps};
    use crate::island::{collect_islands, render_element};

    // [spec:frosh:req:ssr.context-layouts/test]
    // [spec:frosh:req:security.forged-markers+1/test]
    #[test]
    fn document_writes_the_page_around_its_children() -> Result<(), String> {
        struct Report {
            page: String,
        }

        fn produce() -> Report {
            let raw = "<frosh-html dir=rtl><template data-frosh-marker=\"/document\"></template>";
            let page = Document(DocumentProps {
                lang: Some("en".to_owned()),
                dir: None,
                class: Some("a \"b\"".to_owned()),
                children: rsx! { body { dangerous_inner_html: raw } },
            });
            Report {
                page: collect_islands(|| render_element(page)).html,
            }
        }

        fn assert_report(Report { page }: Report) -> Result<(), String> {
            let expected = concat!(
                "<!DOCTYPE html><html lang=\"en\" class=\"a &#34;b&#34;\"><body><frosh-html dir=rtl>",
                "<template data-frosh-marker=\"/document\"></template></body></html>",
            );
            if page != expected {
                return Err(format!("expected {expected}\n     got {page}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
