use std::sync::Arc;

use dioxus::prelude::Element;

use crate::context::Context;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RouteConfig {
    pub skip_app_wrapper: bool,
    pub skip_inherited_layouts: bool,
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
    pub fn apply(&self, mut html: String, config: &RouteConfig) -> String {
        let Some(inner) = &self.inner else {
            return html;
        };
        if !config.skip_inherited_layouts {
            for layout in inner.layouts.iter().rev() {
                html = layout(html);
            }
        }
        if !config.skip_app_wrapper
            && let Some(wrapper) = &inner.app_wrapper
        {
            html = wrapper(html);
        }
        html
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

    pub fn apply(&self, ctx: &Context<S>, mut element: Element, config: &RouteConfig) -> Element {
        let Some(inner) = &self.inner else {
            return element;
        };
        if !config.skip_inherited_layouts {
            for layout in inner.layouts.iter().rev() {
                element = layout(ctx, element);
            }
        }
        if !config.skip_app_wrapper
            && let Some(wrapper) = &inner.app_wrapper
        {
            element = wrapper(ctx, element);
        }
        element
    }
}
