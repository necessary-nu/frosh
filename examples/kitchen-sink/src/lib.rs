pub mod islands;

#[path = "../routes/mod.rs"]
pub mod routes;

#[cfg(not(target_arch = "wasm32"))]
pub mod app;

pub mod generated {
    #![allow(dead_code, unused_imports)]
    include!(concat!(env!("OUT_DIR"), "/frosh_generated.rs"));
}

#[cfg(target_arch = "wasm32")]
pub use generated::{build_island_registry, frosh_hydrate_document, frosh_hydrate_root};

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use crate::generated::DISCOVERED_ISLANDS;
    use crate::routes::ROUTE_MANIFEST;

    #[test]
    fn build_script_discovers_routes_and_islands() {
        assert!(ROUTE_MANIFEST.iter().any(|r| r.url_pattern == "/"));
        assert!(
            ROUTE_MANIFEST
                .iter()
                .any(|r| r.url_pattern == "/blog/:slug")
        );
        assert!(
            ROUTE_MANIFEST
                .iter()
                .any(|r| r.url_pattern == "/docs/*path")
        );
        assert!(ROUTE_MANIFEST.iter().any(|r| r.url_pattern == "/about"));
        assert!(DISCOVERED_ISLANDS.contains(&"Counter"));
        assert!(DISCOVERED_ISLANDS.contains(&"SlotShell"));
        assert!(DISCOVERED_ISLANDS.contains(&"TableRows"));
    }
}
