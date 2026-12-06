use frosh::prelude::*;

use crate::app::AppState;

pub async fn page(ctx: Context<AppState>) -> Element {
    let path = ctx.param("path").unwrap_or_default().to_owned();
    rsx! {
        section {
            h1 { "Docs" }
            code { "{path}" }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use crate::generated::RoutesDocsPathParams;
    use frosh::prelude::FromParams;

    #[test]
    fn docs_route_parses_catchall_path_param() {
        let map = HashMap::from([("path".to_owned(), "a/b".to_owned())]);
        let parsed = RoutesDocsPathParams::from_params(&map).unwrap();
        assert_eq!(parsed.path, "a/b");
    }
}
