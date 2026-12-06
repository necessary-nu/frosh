#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, OnceLock};

use dioxus::prelude::*;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[cfg(not(target_arch = "wasm32"))]
use crate::island::{FroshPageState, collect_islands, has_active_collector, register_slot};

#[derive(Serialize, Deserialize)]
struct SlotWireRef {
    #[serde(rename = "$frosh_slot")]
    id: usize,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Default)]
struct ServerSlot {
    assigned_id: OnceLock<usize>,
    raw_html: String,
    rebased_html: OnceLock<String>,
    nested_state: FroshPageState,
}

// [spec:frosh:def:islands.slot-type]
#[derive(Clone, Debug)]
pub struct Slot {
    #[cfg(not(target_arch = "wasm32"))]
    inner: Arc<ServerSlot>,
    #[cfg(target_arch = "wasm32")]
    id: usize,
}

impl Default for Slot {
    fn default() -> Self {
        Self::placeholder(0)
    }
}

impl PartialEq for Slot {
    fn eq(&self, other: &Self) -> bool {
        self.id() == other.id() && self.html() == other.html()
    }
}

impl Eq for Slot {}

impl Slot {
    #[cfg(not(target_arch = "wasm32"))]
    fn ensure_registered(&self) -> usize {
        if let Some(&id) = self.inner.assigned_id.get() {
            return id;
        }
        if let Some((id, html)) = register_slot(&self.inner.raw_html, &self.inner.nested_state) {
            let _ = self.inner.rebased_html.set(html);
            let _ = self.inner.assigned_id.set(id);
            id
        } else {
            0
        }
    }

    pub fn id(&self) -> usize {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.ensure_registered()
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.id
        }
    }

    pub fn html(&self) -> &str {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = self.ensure_registered();
            self.inner
                .rebased_html
                .get()
                .map(String::as_str)
                .unwrap_or(self.inner.raw_html.as_str())
        }
        #[cfg(target_arch = "wasm32")]
        {
            ""
        }
    }

    // [spec:frosh:req:islands.slot-reviver]
    #[cfg(not(target_arch = "wasm32"))]
    pub fn from_element(element: Element) -> Self {
        let collected = collect_islands(|| {
            let mut renderer = dioxus_ssr::Renderer::new();
            renderer.pre_render = false;
            renderer.render_element(element)
        });
        let slot = Self {
            inner: Arc::new(ServerSlot {
                assigned_id: OnceLock::new(),
                raw_html: collected.html,
                rebased_html: OnceLock::new(),
                nested_state: collected.state,
            }),
        };
        if has_active_collector() {
            let _ = slot.ensure_registered();
        }
        slot
    }

    pub fn placeholder(id: usize) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let assigned_id = OnceLock::new();
            let _ = assigned_id.set(id);
            Self {
                inner: Arc::new(ServerSlot {
                    assigned_id,
                    raw_html: String::new(),
                    rebased_html: OnceLock::new(),
                    nested_state: FroshPageState::default(),
                }),
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            Self { id }
        }
    }
}

impl Serialize for Slot {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        SlotWireRef { id: self.id() }.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Slot {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = SlotWireRef::deserialize(deserializer)?;
        Ok(Self::placeholder(wire.id))
    }
}

// [spec:frosh:req:islands.slot-reviver]
#[component]
pub fn SlotView(slot: Slot) -> Element {
    let slot_id = slot.id();
    #[cfg(not(target_arch = "wasm32"))]
    {
        let html = slot.html().to_owned();
        rsx! {
            div {
                "data-frosh-slot-target": "{slot_id}",
                style: "display:contents",
                dangerous_inner_html: "{html}",
            }
        }
    }

    #[cfg(target_arch = "wasm32")]
    {
        rsx! {
            div {
                "data-frosh-slot-target": "{slot_id}",
                style: "display:contents",
                dangerous_inner_html: "",
            }
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use dioxus::prelude::*;

    use super::{Slot, SlotView};
    use crate::island::collect_islands;

    // [spec:frosh:def:islands.slot-type/test]
    #[test]
    fn slot_serializes_wire_ref_and_emits_template_snapshot() {
        let collected = collect_islands(|| {
            let slot = Slot::from_element(rsx! { p { "server-only" } });
            let wire = serde_json::to_value(&slot).unwrap();
            assert_eq!(wire["$frosh_slot"], slot.id());
            let decoded: Slot = serde_json::from_value(wire).unwrap();
            assert_eq!(decoded.id(), slot.id());
            assert_eq!(decoded.html(), "");
            dioxus_ssr::render_element(rsx! { SlotView { slot } })
        });

        assert!(collected.html.contains("data-frosh-slot-target=\"0\""));
        assert!(collected.html.contains("<p>server-only</p>"));
        assert!(
            collected
                .html
                .contains("<template data-frosh-slot=\"0\"><p>server-only</p></template>")
        );
    }
}
