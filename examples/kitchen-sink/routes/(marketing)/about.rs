use frosh::prelude::*;

use crate::app::AppState;

pub async fn page(_ctx: Context<AppState>) -> Element {
    rsx! {
        section {
            h1 { "About Frosh" }
            a { href: "/about", "About" }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::generated::ROUTE_MANIFEST;

    #[test]
    fn marketing_group_omits_group_prefix() {
        assert!(ROUTE_MANIFEST.iter().any(|r| r.url_pattern == "/about"));
    }
}
