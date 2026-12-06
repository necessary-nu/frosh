pub mod client_head;
pub mod registry;
pub mod slot_reviver;

pub use client_head::{HeadMutation, apply_head_mutations_html, plan_head_mutations};
#[cfg(target_arch = "wasm32")]
pub use client_head::{sync_document_head, sync_mounted_client_heads};
pub use registry::{IslandRegistry, parse_frosh_state};
#[cfg(target_arch = "wasm32")]
pub use registry::{hydrate_document_global, hydrate_root_with_json, install_global_registry};
pub use slot_reviver::extract_slot_templates;
#[cfg(target_arch = "wasm32")]
pub use slot_reviver::revive_slots_in_element;
#[cfg(target_arch = "wasm32")]
pub use wasm_bindgen;
#[cfg(target_arch = "wasm32")]
pub use web_sys;

#[cfg(target_arch = "wasm32")]
pub fn init_client_head_hook() {
    frosh_core::head::register_client_head_sync(sync_mounted_client_heads);
}
