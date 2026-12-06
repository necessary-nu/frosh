use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());

    let routes = frosh_build::scan_routes(&manifest_dir).expect("scan kitchen-sink routes");
    for line in frosh_build::format_rerun_directives(&routes) {
        println!("{line}");
    }
    let manifest_src = frosh_build::generate_routes_manifest(&routes);
    let router_src = frosh_build::generate_fs_router(&routes, "crate::app::AppState")
        .expect("generate kitchen-sink fs router");
    let islands =
        frosh_build::discover_islands(&manifest_dir).expect("discover kitchen-sink islands");
    let island_registry_src = frosh_build::generate_island_registry(&islands);
    let island_names: Vec<String> = islands
        .iter()
        .map(|i| format!("{:?}", i.component))
        .collect();

    let generated = format!(
        "{manifest_src}\n{router_src}\n{island_registry_src}\npub const DISCOVERED_ISLANDS: &[&str] = &[{}];\n",
        island_names.join(", ")
    );
    fs::write(out_dir.join("frosh_generated.rs"), generated).expect("write frosh_generated.rs");
}
