use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use dioxus::dioxus_vdom::{ComponentFunction, VirtualDom, schedule_update};
use dioxus::prelude::*;
use frosh_core::json::{Json, JsonError};

/// Holds the current props of a mounted island so `<Partial>` swaps can update
/// a kept island's props without losing its internal `use_signal` state.
struct LiveProps<P> {
    current: Rc<RefCell<P>>,
    render_again: Rc<OnceCell<Arc<dyn Fn() + Send + Sync>>>,
}

impl<P: Clone + 'static> LiveProps<P> {
    fn mount<M, C>(component: C, props: P) -> (Self, VirtualDom)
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

    fn set(&self, props: P) {
        self.current.replace(props);
        if let Some(render_again) = self.render_again.get() {
            render_again();
        }
    }
}

pub(crate) type PropsUpdater = Box<dyn Fn(&Json) -> Result<(), JsonError>>;
pub(crate) type IslandFactory = Rc<dyn Fn(&Json) -> Result<(VirtualDom, PropsUpdater), JsonError>>;

/// Registry of native Rust `#[island]` components for headless testing.
///
/// Its `register` signature matches `frosh_client::IslandRegistry::register`,
/// so `frosh-build` can generate a native test registry automatically.
// [spec:frosh:req:testing.islands]
#[derive(Clone, Default)]
pub struct TestIslandRegistry {
    factories: Rc<RefCell<HashMap<String, IslandFactory>>>,
}

impl TestIslandRegistry {
    pub fn new() -> Self {
        Self {
            factories: Rc::new(RefCell::new(HashMap::new())),
        }
    }

    /// Registers an island component by name using its prop decoder and inner
    /// Dioxus component function.
    pub fn register<P, M, C>(
        &self,
        name: impl Into<String>,
        decode: impl Fn(&Json) -> Result<P, JsonError> + 'static,
        component: C,
    ) where
        P: Clone + 'static,
        M: 'static,
        C: ComponentFunction<P, M> + Clone + 'static,
    {
        let decode = Rc::new(decode);
        let factory: IslandFactory = Rc::new(move |json: &Json| {
            let props = decode(json)?;
            let (live, vdom) = LiveProps::mount(component.clone(), props);
            let decode_update = Rc::clone(&decode);
            let updater: PropsUpdater = Box::new(move |next_json: &Json| {
                let next_props = decode_update(next_json)?;
                live.set(next_props);
                Ok(())
            });
            Ok((vdom, updater))
        });
        self.factories.borrow_mut().insert(name.into(), factory);
    }

    pub fn contains(&self, name: &str) -> bool {
        self.factories.borrow().contains_key(name)
    }

    pub(crate) fn factory(&self, name: &str) -> Option<IslandFactory> {
        self.factories.borrow().get(name).cloned()
    }
}
