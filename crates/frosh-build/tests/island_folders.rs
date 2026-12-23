//! Finds islands kept beside their routes.

use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use frosh_build::{Builder, discover_islands, discover_js_islands, write_routes_module};

const PAGE: &str = "pub async fn page() {}\n";

fn island(name: &str) -> String {
    format!("#[island]\npub fn {name}() -> Element {{ rsx! {{}} }}\n")
}

struct Project(PathBuf);

impl Project {
    fn with(files: &[(&str, &str)]) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("frosh_beside_{}_{seq}", std::process::id()));
        for (name, text) in files {
            let file = root.join(name);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        }
        Self(root)
    }

    fn island_paths(&self) -> io::Result<Vec<String>> {
        let islands = discover_islands(&self.0)?;
        Ok(islands.into_iter().map(|i| i.module_path).collect())
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// [spec:frosh:req:islands.colocated-folders/test]
#[test]
fn the_registry_follows_the_routes_module() -> Result<(), String> {
    struct Report {
        generated: io::Result<Vec<String>>,
        hand_written: io::Result<Vec<String>>,
        clash: io::Result<Vec<String>>,
    }

    fn produce() -> Report {
        let like = island("Like");
        let generated = Project::with(&[
            ("src/routes/blog/[slug].rs", PAGE),
            ("src/routes/blog/[slug]/_islands/like.rs", &like),
        ]);
        write_routes_module(&generated.0).unwrap();
        Report {
            generated: generated.island_paths(),
            hand_written: Project::with(&[
                ("src/routes/mod.rs", "pub mod blog;"),
                ("src/routes/blog/_islands/like.rs", &like),
            ])
            .island_paths(),
            clash: Project::with(&[
                ("src/islands/like.rs", &like),
                ("src/routes/blog/_islands/like.rs", &like),
            ])
            .island_paths(),
        }
    }

    fn assert_report(
        Report {
            generated,
            hand_written,
            clash,
        }: Report,
    ) -> Result<(), String> {
        let generated = generated.map_err(|err| err.to_string())?;
        if generated != ["routes::blog_slug_islands::_islands::like"] {
            return Err(format!("not where the generated module is: {generated:?}"));
        }
        let hand_written = hand_written.map_err(|err| err.to_string())?;
        if hand_written != ["routes::blog::_islands::like"] {
            return Err(format!("not where Rust would look: {hand_written:?}"));
        }
        match clash {
            Err(err) if err.to_string().contains("src/islands/like.rs") => Ok(()),
            other => Err(format!("two islands share a name: {other:?}")),
        }
    }

    assert_report(produce())
}

// [spec:frosh:req:islands.colocated-folders/test]
#[test]
fn island_folders_are_watched_and_hold_scripts() -> Result<(), String> {
    struct Report {
        watched: Vec<String>,
        scripts: Vec<String>,
    }

    fn produce() -> Report {
        let project = Project::with(&[
            ("routes/index.rs", PAGE),
            (
                "routes/(shop)/_islands/Cart.js",
                "export function mount() {}",
            ),
            ("routes/_islands/_helper.js", "export const n = 1;"),
        ]);
        write_routes_module(&project.0).unwrap();
        let builder = Builder::new()
            .manifest_dir(&project.0)
            .out_dir(project.0.join("out"));
        let builder = builder.target_arch("wasm32").require_frosh_cli(false);
        let report = builder.emit_cargo_directives(false).run().unwrap();
        let root = format!("cargo::rerun-if-changed={}/", project.0.display());
        let watched = report
            .directives
            .iter()
            .filter_map(|line| line.strip_prefix(&root));
        let islands = discover_js_islands(&project.0).unwrap();
        Report {
            watched: watched.map(ToOwned::to_owned).collect(),
            scripts: islands.into_iter().map(|island| island.name).collect(),
        }
    }

    fn assert_report(Report { watched, scripts }: Report) -> Result<(), String> {
        for path in ["routes/mod.rs", "routes/(shop)/_islands", "routes/_islands"] {
            if !watched.iter().any(|line| line == path) {
                return Err(format!("Cargo does not watch {path}: {watched:?}"));
            }
        }
        if watched
            .iter()
            .any(|line| line == "routes" || line == "routes/index.rs")
        {
            return Err(format!(
                "a route is no part of the browser code: {watched:?}"
            ));
        }
        if scripts != ["shop_islands/Cart"] {
            return Err(format!(
                "expected the script by its folder's name: {scripts:?}"
            ));
        }
        Ok(())
    }

    assert_report(produce())
}
