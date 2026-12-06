pub mod islands;

#[cfg(not(target_arch = "wasm32"))]
pub mod app;

#[cfg(not(target_arch = "wasm32"))]
pub mod generated {
    #![allow(dead_code, clippy::useless_format)]
    include!(concat!(env!("OUT_DIR"), "/frosh_generated.rs"));
}

#[cfg(target_arch = "wasm32")]
pub fn build_island_registry() -> frosh::IslandRegistry {
    use islands::{
        __frosh_hydrate_Counter, __frosh_hydrate_OuterCard, __frosh_hydrate_SignalDisplay,
        __frosh_hydrate_SignalTrigger, __frosh_hydrate_SlotShell, __frosh_hydrate_TableRows,
        __frosh_inner_Counter, __frosh_inner_OuterCard, __frosh_inner_SignalDisplay,
        __frosh_inner_SignalTrigger, __frosh_inner_SlotShell, __frosh_inner_TableRows,
    };

    let mut registry = frosh::IslandRegistry::default();
    registry.register("Counter", __frosh_hydrate_Counter, __frosh_inner_Counter);
    registry.register(
        "TableRows",
        __frosh_hydrate_TableRows,
        __frosh_inner_TableRows,
    );
    registry.register(
        "OuterCard",
        __frosh_hydrate_OuterCard,
        __frosh_inner_OuterCard,
    );
    registry.register(
        "SlotShell",
        __frosh_hydrate_SlotShell,
        __frosh_inner_SlotShell,
    );
    registry.register(
        "SignalDisplay",
        __frosh_hydrate_SignalDisplay,
        __frosh_inner_SignalDisplay,
    );
    registry.register(
        "SignalTrigger",
        __frosh_hydrate_SignalTrigger,
        __frosh_inner_SignalTrigger,
    );
    registry
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use crate::generated::{DISCOVERED_ISLANDS, ROUTE_MANIFEST};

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
