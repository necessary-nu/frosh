//! Mounts an island of the page, at once or when its code has arrived.

use std::rc::Rc;

use frosh_core::SignalHold;
use frosh_core::json::Json;
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::js_sys::{Object, Promise};

use super::{GLOBAL_REGISTRY, IslandMounter, Start, abandon_island, mount_island, report_error};
use crate::own_markup::{is_connected, write_attribute};
use crate::slot_reviver::IslandSource;

/// An island on the page that is not mounted yet.
pub(super) struct FoundIsland {
    pub(super) name: String,
    pub(super) id: usize,
    pub(super) props: Json,
    pub(super) element: web_sys::Element,
    pub(super) source: Rc<IslandSource>,
}

impl FoundIsland {
    pub(super) fn mount(self, mounter: Option<IslandMounter>) -> bool {
        let Self {
            name,
            id,
            props,
            element,
            source,
        } = self;
        let mounted = match mounter {
            Some(mounter) => mount_island(&name, &mounter, props, element, &source, Start::Hydrate),
            None => Err("it is not registered".to_owned()),
        };
        if let Err(err) = &mounted {
            report_error(&format!(
                "frosh: island `{name}` ({id}) failed to hydrate: {err}"
            ));
        }
        mounted.is_ok()
    }

    /// Mounts it once its code is there, if it is still on the page then.
    // [spec:frosh:req:islands.load-on-use]
    pub(super) fn mount_when(self, loading: Promise) {
        write_attribute(&self.element, "data-frosh-hydrated", "pending");
        // A navigation would drop the signals that no island has.
        let signals = SignalHold::new(self.source.state().signals.keys());
        spawn_local(async move {
            let loaded = JsFuture::from(loading).await;
            if !is_connected(&self.element) {
                return;
            }
            match loaded {
                Ok(_) => {
                    let mounter = GLOBAL_REGISTRY
                        .with_borrow(|registry| registry.as_ref()?.mounter(&self.name));
                    self.mount(mounter);
                }
                Err(err) => {
                    let Self { name, id, .. } = &self;
                    let err = String::from(Object::from(err).to_string());
                    report_error(&format!(
                        "frosh: the code of island `{name}` ({id}) failed to load: {err}"
                    ));
                    abandon_island(&self.element);
                }
            }
            drop(signals);
        });
    }
}
