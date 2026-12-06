use std::sync::Arc;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RouteConfig {
    pub skip_app_wrapper: bool,
    pub skip_inherited_layouts: bool,
}

pub type LayoutFn = Arc<dyn Fn(String) -> String + Send + Sync>;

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
