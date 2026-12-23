//! The props of a mounted island, which a client navigation can replace.

use std::cell::{OnceCell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use dioxus::dioxus_vdom::{ComponentFunction, schedule_update};
use dioxus::prelude::*;

pub(crate) struct LiveProps<P> {
    current: Rc<RefCell<P>>,
    render_again: Rc<OnceCell<Arc<dyn Fn() + Send + Sync>>>,
}

// [spec:frosh:req:partials.kept-island-props]
impl<P: Clone + 'static> LiveProps<P> {
    /// The component runs in the root scope itself. A scope of its own around
    /// it would not be in the tree that the server rendered.
    pub(crate) fn mount<M, C>(component: C, props: P) -> (Self, VirtualDom)
    where
        M: 'static,
        C: ComponentFunction<P, M>,
    {
        let live = Self {
            current: Rc::new(RefCell::new(props)),
            render_again: Rc::default(),
        };
        let current = Rc::clone(&live.current);
        let render_again = Rc::clone(&live.render_again);
        let root = move || {
            use_hook(|| {
                let _ = render_again.set(schedule_update());
            });
            let props = current.borrow().clone();
            component.rebuild(props)
        };
        (live, VirtualDom::new_with_props(root, ()))
    }

    /// Renders the component again, as if a parent had passed it `props`.
    pub(crate) fn set(&self, props: P) {
        self.current.replace(props);
        if let Some(render_again) = self.render_again.get() {
            render_again();
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use dioxus::dioxus_vdom::NoOpMutations;
    use dioxus::prelude::*;

    use super::LiveProps;

    #[derive(Clone)]
    struct CartProps {
        currency: &'static str,
        start: i32,
        renders: Rc<RefCell<Vec<String>>>,
    }

    fn cart(props: CartProps) -> Element {
        let start = props.start;
        let count = use_signal(|| start);
        let mut renders = props.renders.borrow_mut();
        renders.push(format!("{count} {}, given {start}", props.currency));
        rsx! {}
    }

    // [spec:frosh:req:partials.kept-island-props/test]
    #[test]
    fn new_props_keep_the_state_of_an_island() -> Result<(), String> {
        struct Report {
            renders: Vec<String>,
        }

        fn produce() -> Report {
            let renders = Rc::new(RefCell::new(Vec::new()));
            let props = |currency, start| CartProps {
                currency,
                start,
                renders: Rc::clone(&renders),
            };
            let (live, mut dom) = LiveProps::mount(cart, props("NOK", 1));
            dom.rebuild_in_place();
            for next in [props("SEK", 9), props("EUR", 9)] {
                live.set(next);
                dom.process_events();
                dom.render_immediate(&mut NoOpMutations);
            }
            Report {
                renders: renders.take(),
            }
        }

        fn assert_report(Report { renders }: Report) -> Result<(), String> {
            if renders != ["1 NOK, given 1", "1 SEK, given 9", "1 EUR, given 9"] {
                return Err(format!("the island rendered {renders:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
