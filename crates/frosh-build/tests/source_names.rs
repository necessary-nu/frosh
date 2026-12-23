//! Generates code for source files whose names or places are unusual.
#![cfg(unix)]

use std::fs;
use std::io;
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use frosh_build::{
    Builder, compile_scss_file, discover_islands, discover_js_islands, generate_island_registry,
    scan_routes, write_routes_module,
};

const ISLAND: &str = "#[island]\npub fn Cart() -> Element { rsx! {} }\n";
const PAGE: &str = "pub async fn page() {}\n";

struct Project(PathBuf);

impl Project {
    fn with(files: &[(&str, &str)]) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("frosh_names_{}_{seq}", std::process::id()));
        for (name, text) in files {
            let file = root.join(name);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        }
        Self(root)
    }

    fn registry(&self) -> io::Result<String> {
        Ok(generate_island_registry(&discover_islands(&self.0)?))
    }

    fn routes_module(&self) -> io::Result<String> {
        write_routes_module(&self.0, None)?;
        fs::read_to_string(self.0.join("routes/mod.rs"))
    }

    fn directives(&self) -> io::Result<Vec<String>> {
        let builder = Builder::new()
            .manifest_dir(&self.0)
            .out_dir(self.0.join("out"));
        let builder = builder.target_arch("wasm32").require_frosh_cli(false);
        Ok(builder.emit_cargo_directives(false).run()?.directives)
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn expect_refusal<T: std::fmt::Debug>(outcome: io::Result<T>, why: &str) -> Result<(), String> {
    match outcome {
        Err(err) if err.to_string().contains(why) => Ok(()),
        other => Err(format!("expected an error with {why:?}, got {other:?}")),
    }
}

// [spec:frosh:req:cli.generated-names/test]
#[test]
fn island_modules_are_spelled_as_rust_does() -> Result<(), String> {
    struct Report {
        keyword: io::Result<String>,
        nameless: Vec<(&'static str, io::Result<String>)>,
        helpers: io::Result<String>,
    }

    fn produce() -> Report {
        let nameless = [
            "src/islands/cart-button.rs",
            "src/islands/shop floor/cart.rs",
            "src/islands/self.rs",
            "src/islands/cart.v2.rs",
            "routes/(shop)/_islands/cart.rs",
        ];
        Report {
            keyword: Project::with(&[("src/islands/type/søk.rs", ISLAND)]).registry(),
            nameless: nameless
                .map(|file| (file, Project::with(&[(file, ISLAND)]).registry()))
                .into(),
            helpers: Project::with(&[("src/islands/not-an-island.rs", "pub fn help() {}")])
                .registry(),
        }
    }

    fn assert_report(
        Report {
            keyword,
            nameless,
            helpers,
        }: Report,
    ) -> Result<(), String> {
        let registry = keyword.map_err(|err| err.to_string())?;
        if !registry.contains("crate::islands::r#type::søk::__frosh_hydrate_Cart") {
            return Err(format!("expected a raw identifier: {registry}"));
        }
        for (file, outcome) in nameless {
            expect_refusal(outcome, file)?;
        }
        helpers.map(|_| ()).map_err(|err| err.to_string())
    }

    assert_report(produce())
}

// [spec:frosh:req:cli.source-links/test]
#[test]
fn links_are_followed_but_not_in_circles() -> Result<(), String> {
    struct Report {
        linked: io::Result<Vec<String>>,
        locked: io::Result<String>,
        circles: Vec<(&'static str, io::Result<()>)>,
    }

    fn circle(dir: &str, file: &str, text: &str) -> Project {
        let project = Project::with(&[(&format!("{dir}/a/{file}"), text)]);
        fs::create_dir(project.0.join(dir).join("b")).unwrap();
        symlink("../b", project.0.join(dir).join("a/b")).unwrap();
        symlink("../a", project.0.join(dir).join("b/a")).unwrap();
        project
    }

    fn produce() -> Report {
        let sources = Project::with(&[("src/islands/mod.rs", ""), ("shared/cart.rs", ISLAND)]);
        symlink("../../shared", sources.0.join("src/islands/shared")).unwrap();
        let linked = discover_islands(&sources.0)
            .map(|islands| islands.into_iter().map(|i| i.module_path).collect());

        // Emacs locks a file with a link to nothing.
        let lock = "me@host.1:2";
        let edited = Project::with(&[
            ("routes/index.rs", PAGE),
            ("src/islands/cart.rs", ISLAND),
            ("js_islands/Chart.js", "export function mount() {}"),
        ]);
        symlink(lock, edited.0.join("routes/.#index.rs")).unwrap();
        symlink(lock, edited.0.join("src/islands/.#cart.rs")).unwrap();
        symlink(lock, edited.0.join("js_islands/.#Chart.js")).unwrap();
        let locked = edited.directives().and_then(|_| edited.routes_module());

        let rust = circle("src/islands", "cart.rs", ISLAND);
        let js = circle("js_islands", "Chart.js", "export function mount() {}");
        let routes = circle("routes", "index.rs", PAGE);
        let scss = circle("assets", "styles.scss", "p { margin: 0 }");
        let entry = scss.0.join("assets/a/styles.scss");
        let load_path = scss.0.join("assets");
        Report {
            linked,
            locked,
            circles: vec![
                ("src/islands", discover_islands(&rust.0).map(|_| ())),
                ("js_islands", discover_js_islands(&js.0).map(|_| ())),
                ("routes", scan_routes(&routes.0).map(|_| ())),
                (
                    "assets",
                    compile_scss_file(&entry, &[load_path], false).map(|_| ()),
                ),
            ],
        }
    }

    fn assert_report(
        Report {
            linked,
            locked,
            circles,
        }: Report,
    ) -> Result<(), String> {
        let linked = linked.map_err(|err| err.to_string())?;
        if linked != ["islands::shared::cart"] {
            return Err(format!("expected the linked island: {linked:?}"));
        }
        locked.map_err(|err| format!("an editor's lock was read: {err}"))?;
        for (dir, outcome) in circles {
            expect_refusal(outcome, dir)?;
        }
        Ok(())
    }

    assert_report(produce())
}

// [spec:frosh:req:cli.generated-names/test]
#[test]
fn a_path_cannot_add_a_cargo_directive() -> Result<(), String> {
    struct Report {
        directives: io::Result<Vec<String>>,
    }

    fn produce() -> Report {
        let project = Project::with(&[
            ("assets/styles.scss", "p { margin: 0 }"),
            ("assets/a\ncargo::rustc-cfg=injected.scss", ""),
        ]);
        Report {
            directives: project.directives(),
        }
    }

    fn assert_report(Report { directives }: Report) -> Result<(), String> {
        match directives {
            Err(err) if err.to_string().contains("rustc-cfg=injected") => Ok(()),
            other => Err(format!("expected the path to be refused, got {other:?}")),
        }
    }

    assert_report(produce())
}

// [spec:frosh:req:cli.generated-names/test]
#[test]
fn routes_module_quotes_paths_and_checks_the_state() -> Result<(), String> {
    struct Report {
        backslash: io::Result<String>,
        states: Vec<(&'static str, io::Result<String>)>,
        refused: Vec<(&'static str, io::Result<String>)>,
    }

    fn with_state(toml: &str) -> io::Result<String> {
        Project::with(&[("routes/index.rs", PAGE), ("Cargo.toml", toml)]).routes_module()
    }

    fn produce() -> Report {
        Report {
            backslash: Project::with(&[("routes/a\\b.rs", PAGE)]).routes_module(),
            states: [
                "[package.metadata.frosh] # app\nstate = \"crate::r#type::State\" # shared",
                "[package]\nmetadata.frosh = { state = 'crate::r#type::State' }",
            ]
            .map(|toml| (toml, with_state(toml)))
            .into(),
            refused: [
                "[package.metadata.frosh]\nstate = \"State> { evil() } fn x() -> Vec<u8\"",
                "[package.metadata.frosh]\nstate = \"crate::State // shared\"",
                "[package.metadata.frosh]\nstate = 3",
                "[package.metadata.frosh\nstate = \"crate::State\"",
            ]
            .map(|toml| (toml, with_state(toml)))
            .into(),
        }
    }

    fn assert_report(
        Report {
            backslash,
            states,
            refused,
        }: Report,
    ) -> Result<(), String> {
        let module = backslash.map_err(|err| err.to_string())?;
        if !module.contains(r#"#[path = "a\\b.rs"]"#) {
            return Err(format!("expected the file's own name: {module}"));
        }
        for (toml, module) in states {
            let module = module.map_err(|err| err.to_string())?;
            if !module.contains("FsRouter<crate::r#type::State>") {
                return Err(format!("{toml} gave {module}"));
            }
        }
        for (toml, outcome) in refused {
            expect_refusal(outcome, "Cargo.toml").map_err(|err| format!("{toml}: {err}"))?;
        }
        Ok(())
    }

    assert_report(produce())
}
