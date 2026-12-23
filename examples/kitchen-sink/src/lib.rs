pub mod islands;

#[path = "../routes/mod.rs"]
pub mod routes;

#[cfg(server)]
pub mod app;

#[cfg(server)]
pub mod navigation;

frosh::include_islands!();

#[cfg(all(test, server))]
mod tests {
    use crate::generated::ISLAND_MANIFEST;
    use crate::routes::ROUTE_MANIFEST;

    #[test]
    fn build_script_discovers_routes_and_islands() {
        const { assert!(cfg!(server) && !cfg!(browser)) };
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
        let island_names: Vec<&str> = ISLAND_MANIFEST.iter().map(|i| i.name).collect();
        assert!(island_names.contains(&"Counter"));
        assert!(island_names.contains(&"SlotShell"));
        assert!(island_names.contains(&"TableRows"));
    }
}
