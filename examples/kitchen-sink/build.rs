use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());

    let islands =
        frosh_build::discover_islands(&manifest_dir).expect("discover kitchen-sink islands");
    for island in &islands {
        println!("cargo:rerun-if-changed={}", island.source_file.display());
    }
    println!(
        "cargo:rerun-if-changed={}",
        manifest_dir.join("src/islands").display()
    );
    let island_registry_src = frosh_build::generate_island_registry(&islands);
    let island_names: Vec<String> = islands
        .iter()
        .map(|i| format!("{:?}", i.component))
        .collect();

    let generated = format!(
        "{island_registry_src}\npub const DISCOVERED_ISLANDS: &[&str] = &[{}];\n",
        island_names.join(", ")
    );
    fs::write(out_dir.join("frosh_generated.rs"), generated).expect("write frosh_generated.rs");
}
