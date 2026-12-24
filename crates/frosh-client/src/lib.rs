#[cfg(target_arch = "wasm32")]
mod client_head;
#[cfg(target_arch = "wasm32")]
mod island_parts;
#[cfg(target_arch = "wasm32")]
mod json_bridge;
#[cfg(any(test, target_arch = "wasm32"))]
mod live_props;
#[cfg(target_arch = "wasm32")]
mod own_markup;
#[cfg(target_arch = "wasm32")]
mod page_events;
pub mod registry;
#[cfg(target_arch = "wasm32")]
mod restart;
#[cfg(target_arch = "wasm32")]
mod signal_bridge;
#[cfg(target_arch = "wasm32")]
mod slot_reviver;

pub use registry::IslandRegistry;
#[cfg(target_arch = "wasm32")]
pub use registry::{hydrate_document_global, hydrate_root_with_json, install_global_registry};
#[cfg(target_arch = "wasm32")]
pub use wasm_bindgen;
#[cfg(target_arch = "wasm32")]
pub use web_sys;
