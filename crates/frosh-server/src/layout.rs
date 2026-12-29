use std::sync::Arc;

use dioxus::prelude::Element;
use frosh_core::markers::wrap_html;

use crate::context::Context;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RouteConfig {
    pub skip_app_wrapper: bool,
    pub skip_inherited_layouts: bool,
    /// Leaves the route out of the sitemap that [`App::sitemap`](crate::App::sitemap)
    /// makes.
    pub skip_sitemap: bool,
}

pub type LayoutFn = Arc<dyn Fn(String) -> String + Send + Sync>;

// [spec:frosh:req:ssr.context-layouts]
pub type RsxLayoutFn<S> = Arc<dyn Fn(&Context<S>, Element) -> Element + Send + Sync>;

#[derive(Clone, Default)]
struct LayoutChainInner {
    app_wrapper: Option<LayoutFn>,
    layouts: Vec<LayoutFn>,
}

#[derive(Clone, Default)]
pub struct LayoutChain {
    inner: Option<Arc<LayoutChainInner>>,
}

impl LayoutChain {
    fn inner_mut(&mut self) -> &mut LayoutChainInner {
        let arc = self
            .inner
            .get_or_insert_with(|| Arc::new(LayoutChainInner::default()));
        Arc::make_mut(arc)
    }

    pub fn set_app_wrapper(&mut self, wrapper: impl Fn(String) -> String + Send + Sync + 'static) {
        self.inner_mut().app_wrapper = Some(Arc::new(wrapper));
    }

    pub fn push_layout(&mut self, layout: impl Fn(String) -> String + Send + Sync + 'static) {
        self.inner_mut().layouts.push(Arc::new(layout));
    }

    pub fn extend(&self, child: &LayoutChain) -> LayoutChain {
        match (&self.inner, &child.inner) {
            (None, None) => LayoutChain::default(),
            (Some(_), None) => self.clone(),
            (None, Some(_)) => child.clone(),
            (Some(parent), Some(child_inner)) => {
                let mut layouts =
                    Vec::with_capacity(parent.layouts.len() + child_inner.layouts.len());
                layouts.extend(parent.layouts.iter().cloned());
                layouts.extend(child_inner.layouts.iter().cloned());
                LayoutChain {
                    inner: Some(Arc::new(LayoutChainInner {
                        app_wrapper: child_inner
                            .app_wrapper
                            .clone()
                            .or_else(|| parent.app_wrapper.clone()),
                        layouts,
                    })),
                }
            }
        }
    }

    // [spec:frosh:req:routing.route-exports]
    pub(crate) fn opting_out(mut self, config: &RouteConfig) -> Self {
        if self.inner.is_some() && *config != RouteConfig::default() {
            let inner = self.inner_mut();
            if config.skip_app_wrapper {
                inner.app_wrapper = None;
            }
            if config.skip_inherited_layouts {
                inner.layouts.clear();
            }
        }
        self
    }

    // [spec:frosh:sem:app.layout-hooks]
    // [spec:frosh:req:security.forged-markers+1]
    pub fn apply(&self, html: String, config: &RouteConfig) -> String {
        let Some(inner) = &self.inner else {
            return html;
        };
        let layouts = match config.skip_inherited_layouts {
            true => &[][..],
            false => &inner.layouts,
        };
        let wrapper = inner.app_wrapper.as_ref();
        let wrapper = wrapper.filter(|_| !config.skip_app_wrapper);
        if layouts.is_empty() && wrapper.is_none() {
            return html;
        }
        wrap_html(html, |html| {
            let layouts = layouts.iter().rev().chain(wrapper);
            layouts.fold(html, |html, layout| layout(html))
        })
    }
}

struct RsxLayoutChainInner<S> {
    app_wrapper: Option<RsxLayoutFn<S>>,
    layouts: Vec<RsxLayoutFn<S>>,
}

impl<S> Clone for RsxLayoutChainInner<S> {
    fn clone(&self) -> Self {
        Self {
            app_wrapper: self.app_wrapper.clone(),
            layouts: self.layouts.clone(),
        }
    }
}

impl<S> Default for RsxLayoutChainInner<S> {
    fn default() -> Self {
        Self {
            app_wrapper: None,
            layouts: Vec::new(),
        }
    }
}

// [spec:frosh:req:ssr.context-layouts]
pub struct RsxLayoutChain<S = ()> {
    inner: Option<Arc<RsxLayoutChainInner<S>>>,
}

impl<S> Clone for RsxLayoutChain<S> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

impl<S> Default for RsxLayoutChain<S> {
    fn default() -> Self {
        Self { inner: None }
    }
}

impl<S> RsxLayoutChain<S> {
    fn inner_mut(&mut self) -> &mut RsxLayoutChainInner<S> {
        let arc = self
            .inner
            .get_or_insert_with(|| Arc::new(RsxLayoutChainInner::default()));
        Arc::make_mut(arc)
    }

    pub fn set_app_wrapper(
        &mut self,
        wrapper: impl Fn(&Context<S>, Element) -> Element + Send + Sync + 'static,
    ) {
        self.inner_mut().app_wrapper = Some(Arc::new(wrapper));
    }

    pub fn push_layout(
        &mut self,
        layout: impl Fn(&Context<S>, Element) -> Element + Send + Sync + 'static,
    ) {
        self.inner_mut().layouts.push(Arc::new(layout));
    }

    pub fn extend(&self, child: &RsxLayoutChain<S>) -> RsxLayoutChain<S> {
        match (&self.inner, &child.inner) {
            (None, None) => RsxLayoutChain::default(),
            (Some(_), None) => self.clone(),
            (None, Some(_)) => child.clone(),
            (Some(parent), Some(child_inner)) => {
                let mut layouts =
                    Vec::with_capacity(parent.layouts.len() + child_inner.layouts.len());
                layouts.extend(parent.layouts.iter().cloned());
                layouts.extend(child_inner.layouts.iter().cloned());
                RsxLayoutChain {
                    inner: Some(Arc::new(RsxLayoutChainInner {
                        app_wrapper: child_inner
                            .app_wrapper
                            .clone()
                            .or_else(|| parent.app_wrapper.clone()),
                        layouts,
                    })),
                }
            }
        }
    }

    // [spec:frosh:req:routing.route-exports]
    pub(crate) fn opting_out(mut self, config: &RouteConfig) -> Self {
        if self.inner.is_some() && *config != RouteConfig::default() {
            let inner = self.inner_mut();
            if config.skip_app_wrapper {
                inner.app_wrapper = None;
            }
            if config.skip_inherited_layouts {
                inner.layouts.clear();
            }
        }
        self
    }

    pub fn is_empty(&self) -> bool {
        self.inner
            .as_ref()
            .is_none_or(|inner| inner.app_wrapper.is_none() && inner.layouts.is_empty())
    }

    pub fn has_app_wrapper(&self) -> bool {
        self.inner
            .as_ref()
            .is_some_and(|inner| inner.app_wrapper.is_some())
    }

    /// A page or layout that failed ends it: `rsx!` shows an element with an
    /// error as nothing.
    // [spec:frosh:req:ssr.failed-components+1]
    pub fn apply(&self, ctx: &Context<S>, mut element: Element, config: &RouteConfig) -> Element {
        let Some(inner) = &self.inner else {
            return element;
        };
        if !config.skip_inherited_layouts {
            for layout in inner.layouts.iter().rev() {
                element = layout(ctx, Ok(element?));
            }
        }
        if !config.skip_app_wrapper
            && let Some(wrapper) = &inner.app_wrapper
        {
            element = wrapper(ctx, Ok(element?));
        }
        element
    }
}

#[cfg(test)]
mod tests {
    use dioxus::prelude::*;
    use frosh_core::{Document, Head, Partial};

    use crate::{App, RenderOptions, RouteConfig};

    // [spec:frosh:req:partials.page-head/test]
    #[tokio::test]
    async fn delta_holds_every_head_outside_islands() -> Result<(), String> {
        struct Report {
            partial: String,
        }

        async fn produce() -> Report {
            #[component]
            fn Themed() -> Element {
                let content = || rsx! { frosh_core::Head { style { "island {{}}" } } };
                let props = frosh_core::serde_json::json!({});
                frosh_core::island::render_island_boundary("Themed", None, None, props, (), content)
            }
            let client = App::<()>::new()
                .rsx_layout(|_ctx, page| {
                    rsx! {
                        Head {
                            title { "Layout" }
                            style { "layout {{}}" }
                        }
                        {page}
                    }
                })
                .get("/", |ctx| async move {
                    ctx.render(rsx! {
                        frosh_core::Head { title { "Page" } }
                        frosh_core::Partial { name: "main",
                            Themed {}
                        }
                    })
                })
                .test_client();
            let response = client.get("/").header("Frosh-Partial", "true").send().await;
            Report {
                partial: response.0.into_body().into_string().await.unwrap(),
            }
        }

        fn assert_report(Report { partial }: Report) -> Result<(), String> {
            let delta = "<template data-frosh-head-delta=\"true\"><style>layout {}</style><title>Page</title></template>";
            if !partial.starts_with(delta) {
                return Err(format!("expected {delta} first in {partial}"));
            }
            let island =
                "<template data-frosh-client-head=\"true\"><style>island {}</style></template>";
            if !partial.contains(island) {
                return Err(format!("the island does not say what it has: {partial}"));
            }
            Ok(())
        }

        assert_report(produce().await)
    }

    // [spec:frosh:req:partials.layout-regions/test]
    #[tokio::test]
    async fn partial_requests_render_regions_in_layouts() -> Result<(), String> {
        struct Report {
            page: String,
            streamed: String,
            opted_out: String,
            string_layout: String,
            without_regions: String,
        }

        async fn partial(app: App<()>, path: &str) -> String {
            let request = app
                .test_client()
                .get(path)
                .header("Frosh-Partial", "true")
                .send()
                .await;
            request.0.into_body().into_string().await.unwrap()
        }

        async fn produce() -> Report {
            let app = || {
                App::<()>::new()
                    .rsx_app_wrapper(|_ctx, children| {
                        rsx! {
                            Document { lang: "en",
                                head { title { "Site" } }
                                body {
                                    Partial { name: "banner", p { "Banner" } }
                                    {children}
                                }
                            }
                        }
                    })
                    .rsx_layout(|ctx, children| {
                        let path = ctx.url().path().to_owned();
                        rsx! {
                            nav { "Menu" }
                            Partial { name: "main",
                                h2 { "{path}" }
                                {children}
                            }
                        }
                    })
                    .page("/page", |_ctx| async {
                        rsx! {
                            Head { title { "Page" } }
                            p { "Content" }
                        }
                    })
                    .get("/stream", |ctx| async move {
                        ctx.render_stream(|suspense| {
                            suspense.boundary(rsx! { "Loading" }, async {
                                rsx! { p { "Late" } }
                            })
                        })
                    })
                    .get("/more", |ctx| async move {
                        let bare = RouteConfig {
                            skip_app_wrapper: true,
                            skip_inherited_layouts: true,
                            ..RouteConfig::default()
                        };
                        ctx.render_with(
                            rsx! { Partial { name: "feed", li { "More" } } },
                            RenderOptions::default().route_config(bare),
                        )
                    })
            };
            let string_layout = App::<()>::new()
                .layout(|inner| format!("<nav>Menu</nav><article>{inner}</article>"))
                .page("/page", |_ctx| async {
                    rsx! { Partial { name: "main", p { "Content" } } }
                });
            let without_regions = App::<()>::new()
                .rsx_app_wrapper(|_ctx, children| {
                    rsx! { Document { lang: "en", body { {children} } } }
                })
                .page("/page", |_ctx| async {
                    rsx! { p { "Content" } }
                });
            Report {
                page: partial(app(), "/page").await,
                streamed: partial(app(), "/stream").await,
                opted_out: partial(app(), "/more").await,
                string_layout: partial(string_layout, "/page").await,
                without_regions: partial(without_regions, "/page").await,
            }
        }

        fn assert_report(
            Report {
                page,
                streamed,
                opted_out,
                string_layout,
                without_regions,
            }: Report,
        ) -> Result<(), String> {
            let region = |name: &str, html: &str| {
                format!("<!--frosh-partial:{name}:replace-->{html}<!--/frosh-partial-->")
            };
            let banner = region("banner", "<p>Banner</p>");
            let main = |html: &str| banner.clone() + &region("main", html);
            for (label, got, expected) in [
                (
                    "page",
                    page,
                    "<template data-frosh-head-delta=\"true\"><title>Page</title></template>"
                        .to_owned()
                        + &main("<h2>/page</h2><p>Content</p>"),
                ),
                (
                    "streamed page",
                    streamed,
                    main("<h2>/stream</h2><p>Late</p>"),
                ),
                ("opted out", opted_out, region("feed", "<li>More</li>")),
                (
                    "string layout",
                    string_layout,
                    region("main", "<p>Content</p>"),
                ),
                (
                    "no regions",
                    without_regions,
                    "<!DOCTYPE html><html lang=\"en\"><body><p>Content</p></body></html>"
                        .to_owned(),
                ),
            ] {
                if crate::ssr::partial_parts(&got).concat() != expected {
                    return Err(format!("{label}: expected {expected}, got {got}"));
                }
            }
            Ok(())
        }

        assert_report(produce().await)
    }
}
