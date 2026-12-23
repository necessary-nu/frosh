use frosh::prelude::*;

use super::plural::plural;

#[island]
pub fn LikeButton(likes: u32) -> Element {
    let mut likes = use_signal(|| likes);
    rsx! {
        button { onclick: move |_| likes += 1, {plural(likes(), "like")} }
    }
}

#[cfg(test)]
mod tests {
    use super::{LikeButton, LikeButtonProps};

    #[test]
    fn the_server_shows_the_first_state() -> Result<(), String> {
        struct Report {
            html: String,
        }

        fn produce() -> Report {
            Report {
                html: frosh::render_element(LikeButton(LikeButtonProps {
                    likes: 1,
                    frosh_key: None,
                })),
            }
        }

        fn assert_report(Report { html }: Report) -> Result<(), String> {
            if !html.contains("<button>1 like</button>") {
                return Err(format!("unexpected first state: {html}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
