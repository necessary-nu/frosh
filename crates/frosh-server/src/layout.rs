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
pub struct LayoutChain {
    app_wrapper: Option<LayoutFn>,
    layouts: Vec<LayoutFn>,
}

impl LayoutChain {
    pub fn set_app_wrapper(&mut self, wrapper: impl Fn(String) -> String + Send + Sync + 'static) {
        self.app_wrapper = Some(Arc::new(wrapper));
    }

    pub fn push_layout(&mut self, layout: impl Fn(String) -> String + Send + Sync + 'static) {
        self.layouts.push(Arc::new(layout));
    }

    pub fn extend(&self, child: &LayoutChain) -> LayoutChain {
        let mut layouts = self.layouts.clone();
        layouts.extend(child.layouts.iter().cloned());
        LayoutChain {
            app_wrapper: child
                .app_wrapper
                .clone()
                .or_else(|| self.app_wrapper.clone()),
            layouts,
        }
    }

    // [spec:frosh:sem:app.layout-hooks]
    pub fn apply(&self, mut html: String, config: &RouteConfig) -> String {
        if !config.skip_inherited_layouts {
            for layout in self.layouts.iter().rev() {
                html = layout(html);
            }
        }
        if !config.skip_app_wrapper
            && let Some(wrapper) = &self.app_wrapper
        {
            html = wrapper(html);
        }
        html
    }
}

// [spec:frosh:req:ssr.context-layouts]
pub struct RsxLayoutChain<S = ()> {
    app_wrapper: Option<RsxLayoutFn<S>>,
    layouts: Vec<RsxLayoutFn<S>>,
}

impl<S> Clone for RsxLayoutChain<S> {
    fn clone(&self) -> Self {
        Self {
            app_wrapper: self.app_wrapper.clone(),
            layouts: self.layouts.clone(),
        }
    }
}

impl<S> Default for RsxLayoutChain<S> {
    fn default() -> Self {
        Self {
            app_wrapper: None,
            layouts: Vec::new(),
        }
    }
}

impl<S> RsxLayoutChain<S> {
    pub fn set_app_wrapper(
        &mut self,
        wrapper: impl Fn(&Context<S>, Element) -> Element + Send + Sync + 'static,
    ) {
        self.app_wrapper = Some(Arc::new(wrapper));
    }

    pub fn push_layout(
        &mut self,
        layout: impl Fn(&Context<S>, Element) -> Element + Send + Sync + 'static,
    ) {
        self.layouts.push(Arc::new(layout));
    }

    pub fn extend(&self, child: &RsxLayoutChain<S>) -> RsxLayoutChain<S> {
        let mut layouts = self.layouts.clone();
        layouts.extend(child.layouts.iter().cloned());
        RsxLayoutChain {
            app_wrapper: child
                .app_wrapper
                .clone()
                .or_else(|| self.app_wrapper.clone()),
            layouts,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.app_wrapper.is_none() && self.layouts.is_empty()
    }

    pub fn has_app_wrapper(&self) -> bool {
        self.app_wrapper.is_some()
    }

    pub fn apply(&self, ctx: &Context<S>, mut element: Element, config: &RouteConfig) -> Element {
        if !config.skip_inherited_layouts {
            for layout in self.layouts.iter().rev() {
                element = layout(ctx, element);
            }
        }
        if !config.skip_app_wrapper
            && let Some(wrapper) = &self.app_wrapper
        {
            element = wrapper(ctx, element);
        }
        element
    }
}
