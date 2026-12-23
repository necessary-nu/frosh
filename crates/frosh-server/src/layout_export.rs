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
