use frosh::prelude::*;

#[island]
pub fn Newsletter(label: String) -> Element {
    let mut joined = use_signal(|| false);
    rsx! {
        button { onclick: move |_| joined.set(true),
            if joined() { "Welcome!" } else { "{label}" }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Newsletter, NewsletterProps};

    #[test]
    fn the_server_shows_the_first_state() -> Result<(), String> {
        struct Report {
            html: String,
        }

        fn produce() -> Report {
            Report {
                html: frosh::render_element(Newsletter(NewsletterProps {
                    label: "Subscribe".to_owned(),
                    frosh_key: None,
                })),
            }
        }

        fn assert_report(Report { html }: Report) -> Result<(), String> {
            if !html.contains("<button>Subscribe</button>") {
                return Err(format!("unexpected first state: {html}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
