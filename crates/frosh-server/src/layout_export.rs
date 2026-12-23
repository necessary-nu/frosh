use dioxus::prelude::Element;

use crate::context::Context;
use crate::layout::{LayoutChain, RsxLayoutChain};

pub struct HtmlLayout;
pub struct RsxLayout;

/// What `_layout.rs` and `_app.rs` may export: a function over rendered HTML or
/// one over RSX. The generated router cannot name the shape of a re-exported
/// function, so the compiler picks the implementation.
#[diagnostic::on_unimplemented(
    message = "a `layout` or `app_wrapper` export must be a function of `&Context<S>` and `Element`"
)]
pub trait LayoutExport<S, M> {
    fn set_app_wrapper(self, html: &mut LayoutChain, rsx: &mut RsxLayoutChain<S>);
    fn push_layout(self, html: &mut LayoutChain, rsx: &mut RsxLayoutChain<S>);
}

impl<S, F> LayoutExport<S, HtmlLayout> for F
where
    F: Fn(String) -> String + Send + Sync + 'static,
{
    fn set_app_wrapper(self, html: &mut LayoutChain, _rsx: &mut RsxLayoutChain<S>) {
        html.set_app_wrapper(self);
    }

    fn push_layout(self, html: &mut LayoutChain, _rsx: &mut RsxLayoutChain<S>) {
        html.push_layout(self);
    }
}

impl<S, F> LayoutExport<S, RsxLayout> for F
where
    F: Fn(&Context<S>, Element) -> Element + Send + Sync + 'static,
{
    fn set_app_wrapper(self, _html: &mut LayoutChain, rsx: &mut RsxLayoutChain<S>) {
        rsx.set_app_wrapper(self);
    }

    fn push_layout(self, _html: &mut LayoutChain, rsx: &mut RsxLayoutChain<S>) {
        rsx.push_layout(self);
    }
}

#[cfg(test)]
mod tests {
    use dioxus::prelude::*;

    use crate::{App, Context, FsRoute, FsRouter};

    // [spec:frosh:req:ssr.context-layouts/test]
    #[tokio::test]
    async fn layout_exports_take_html_or_rsx() -> Result<(), String> {
        struct Report {
            body: String,
        }

        fn html(inner: String) -> String {
            format!("<html-layout>{inner}</html-layout>")
        }

        fn rsx_layout<S: 'static>(_ctx: &Context<S>, children: Element) -> Element {
            rsx! { main { {children} } }
        }

        fn rsx_app(_ctx: &Context, children: Element) -> Element {
            rsx! { section { {children} } }
        }

        async fn produce() -> Report {
            let route = FsRoute::page("/", |_ctx| async {
                rsx! { "page" }
            })
            .with_app_wrapper_export(rsx_app)
            .with_layout_export(rsx_layout)
            .with_app_wrapper_export(|inner: String| format!("<html-app>{inner}</html-app>"))
            .with_layout_export(html);
            let client = App::<()>::new()
                .fs_routes(FsRouter::default().route(route))
                .test_client();
            let page = client.get("/").send().await;
            Report {
                body: page.0.into_body().into_string().await.unwrap_or_default(),
            }
        }

        fn assert_report(Report { body }: Report) -> Result<(), String> {
            let page = "<section><main>page</main></section>";
            if !body.contains(&html(page.to_owned())) || !body.contains("<html-app>") {
                return Err(format!("expected both shapes of wrapper: {body}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}
