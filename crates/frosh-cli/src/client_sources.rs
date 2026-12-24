//! Records what the client was built from, for a starting app to compare.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{MAIN_SEPARATOR, Path, PathBuf};

use frosh_server::{island_files, source_fingerprint};
use serde::{Deserialize, Serialize};

use crate::build::{BuildConfig, BuildPlan, sources_of};
use crate::local_crates::local_crates;

/// What a client was built from, by paths that still tell it once the client or the
/// project has been moved.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientSources {
    /// The project's directory, from the output directory.
    pub project: String,
    /// The fingerprint of each source by its path from the project. A file that has
    /// none is known, but the islands do not depend on what is in it.
    pub files: BTreeMap<String, Option<String>>,
}

/// Names a module only if the code of an island refers to it and Cargo compiled
/// it for the browser. Cargo compiles most of the crate for it, and a warning
/// about every edit to the app's state, say, would soon be ignored.
// [spec:frosh:req:cli.stale-assets-warning+4]
pub(crate) fn client_sources(
    config: &BuildConfig,
    plan: &BuildPlan,
    scripts: &BTreeSet<PathBuf>,
) -> io::Result<ClientSources> {
    let project = fs::canonicalize(&config.project_dir)?;
    let out_dir = fs::canonicalize(&config.out_dir)?;
    let known = island_files(&project);
    let is_rust = |file: &&PathBuf| file.extension().is_some_and(|ext| ext == "rs");
    let rust = known.iter().filter(is_rust).cloned().collect();
    let own = plan.workspace.package_in(&project);
    let mut used = match sources_of(&plan.wasm) {
        Ok(compiled) => {
            let compiled = compiled.iter();
            let compiled = compiled.filter_map(|file| fs::canonicalize(file).ok());
            let compiled = compiled.collect();
            let crates = local_crates(&project, own, &compiled);
            let mut used = frosh_build::modules_used_by(&project, rust, &crates);
            used.retain(|file| compiled.contains(file));
            used
        }
        Err(_) => {
            let own = local_crates(&project, own, &BTreeSet::new());
            frosh_build::modules_used_by(&project, rust, &own)
        }
    };
    used.extend(scripts.iter().cloned());

    let files: BTreeSet<&PathBuf> = known.iter().chain(&used).collect();
    let files = files.into_iter().filter_map(|file| {
        let is_used = used.contains(&fs::canonicalize(file).ok()?);
        let fingerprint = is_used.then(|| Some(source_fingerprint(&fs::read(file).ok()?)));
        Some((relative_path(&project, file), fingerprint.flatten()))
    });
    Ok(ClientSources {
        project: relative_path(&out_dir, &project),
        files: files.collect(),
    })
}

fn relative_path(from: &Path, to: &Path) -> String {
    let shared = from.iter().zip(to).take_while(|(a, b)| a == b).count();
    let up = from.iter().skip(shared).map(|_| "..".as_ref());
    let path: PathBuf = up.chain(to.iter().skip(shared)).collect();
    path.to_string_lossy().replace(MAIN_SEPARATOR, "/")
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use frosh_server::source_fingerprint;

    use super::{ClientSources, client_sources};
    use crate::build::{BuildConfig, plan_build_commands};

    // [spec:frosh:req:cli.stale-assets-warning+4/test]
    #[test]
    fn manifests_record_what_islands_have_from_elsewhere() -> Result<(), String> {
        const FILES: [(&str, &str); 17] = [
            (
                "web/app/Cargo.toml",
                "[package]\nname = \"demo\"\n[lib]\ncrate-type = [\"cdylib\"]\n\
                 [workspace]\n[dependencies]\n\
                 shared-types = { path = \"../../shared/types\" }\n\
                 kit = { path = \"../kit\", package = \"ui-kit\" }\n\
                 patched = \"1\"\n[patch.crates-io]\npatched = { path = \"../patched\" }",
            ),
            ("web/app/src/lib.rs", ""),
            (
                "web/app/src/islands/list.rs",
                "use shared_types::{Row, title}; use patched::fix::Fix;",
            ),
            (
                "web/app/routes/blog/_islands/like.rs",
                "use crate::colours; use kit::icon;",
            ),
            ("web/app/src/colours.rs", ""),
            ("shared/Cargo.toml", "[workspace]\nmembers = [\"types\"]"),
            (
                "shared/types/Cargo.toml",
                "[package]\nname = \"shared-types\"\n[lib]\npath = \"types.rs\"",
            ),
            (
                "shared/types/types.rs",
                "mod rows; pub use rows::Row; pub mod admin; mod words; pub fn title() { words::all() }",
            ),
            ("shared/types/rows.rs", ""),
            ("shared/types/words.rs", ""),
            ("shared/types/admin.rs", ""),
            (
                "web/kit/Cargo.toml",
                "[package]\nname = \"ui-kit\"\n[workspace]",
            ),
            ("web/kit/src/lib.rs", "pub mod icon;"),
            ("web/kit/src/icon.rs", ""),
            (
                "web/patched/Cargo.toml",
                "[package]\nname = \"patched\"\nversion = \"1.0.1\"\n[workspace]",
            ),
            ("web/patched/src/lib.rs", "pub mod fix;"),
            ("web/patched/src/fix.rs", ""),
        ];

        struct Report {
            used: Vec<PathBuf>,
        }

        fn produce() -> Report {
            let root = std::env::temp_dir().join(format!("frosh-elsewhere-{}", std::process::id()));
            for (file, text) in FILES {
                let file = root.join(file);
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                fs::write(file, text).unwrap();
            }
            let root = fs::canonicalize(root).unwrap();
            fs::write(root.join("mapped.ts"), "").unwrap();
            let config = BuildConfig {
                out_dir: root.join("out"),
                ..BuildConfig::for_project(root.join("web/app"))
            };
            fs::create_dir_all(&config.out_dir).unwrap();
            let mut plan = plan_build_commands(&config, None).unwrap();
            plan.wasm = root.join("demo.wasm");
            let compiled = FILES.iter().filter(|(file, _)| file.ends_with(".rs"));
            let compiled = compiled.map(|(file, _)| root.join(file).display().to_string());
            let compiled: Vec<String> = compiled.collect();
            let dep_info = format!("demo.wasm: {}\n", compiled.join(" "));
            fs::write(root.join("demo.d"), dep_info).unwrap();
            let scripts = [root.join("mapped.ts")].into();
            let sources = client_sources(&config, &plan, &scripts).unwrap();
            let project = config.out_dir.join(sources.project);
            let used = sources.files.into_iter();
            let used = used.filter(|(_, print)| print.is_some());
            let used = used.map(|(file, _)| fs::canonicalize(project.join(file)).unwrap());
            let used = used.map(|file| file.strip_prefix(&root).unwrap().to_path_buf());
            let used = used.collect();
            let _ = fs::remove_dir_all(&root);
            Report { used }
        }

        fn assert_report(Report { used }: Report) -> Result<(), String> {
            let others = [
                "shared/types/admin.rs",
                "web/app/src/lib.rs",
                "web/kit/src/lib.rs",
                "web/patched/src/lib.rs",
            ];
            let compiled = FILES.iter().map(|(file, _)| *file);
            let compiled = compiled.filter(|file| file.ends_with(".rs"));
            for file in compiled.chain(["mapped.ts"]) {
                let is_used = used.contains(&PathBuf::from(file));
                if is_used == others.contains(&file) {
                    return Err(format!("{file} is recorded: {is_used}, in {used:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.stale-assets-warning+4/test]
    #[test]
    fn the_root_of_an_app_can_be_anywhere() -> Result<(), String> {
        const FILES: [(&str, &str); 5] = [
            (
                "Cargo.toml",
                "[package]\nname = \"demo\"\n\
                 [lib]\npath = \"code/app.rs\"\ncrate-type = [\"cdylib\"]",
            ),
            (
                "code/app.rs",
                "#[path = \"../islands/mod.rs\"] pub mod islands; mod theme; mod state;\n\
                 pub use theme::Tone; pub use state::State;",
            ),
            ("code/theme.rs", ""),
            ("code/state.rs", ""),
            ("islands/mod.rs", "use crate::Tone;"),
        ];

        struct Report {
            has_theme: bool,
            has_state: bool,
        }

        fn produce() -> Report {
            let root = std::env::temp_dir().join(format!("frosh-own-root-{}", std::process::id()));
            for (file, text) in FILES {
                let file = root.join(file);
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                fs::write(file, text).unwrap();
            }
            let config = BuildConfig {
                out_dir: root.join("dist"),
                ..BuildConfig::for_project(&root)
            };
            fs::create_dir_all(&config.out_dir).unwrap();
            let mut plan = plan_build_commands(&config, None).unwrap();
            plan.wasm = root.join("demo.wasm");
            let compiled = FILES[1..].iter().map(|(file, _)| root.join(file));
            let compiled: Vec<_> = compiled.map(|file| file.display().to_string()).collect();
            let dep_info = format!("demo.wasm: {}\n", compiled.join(" "));
            fs::write(root.join("demo.d"), dep_info).unwrap();
            let sources = client_sources(&config, &plan, &Default::default()).unwrap();
            let _ = fs::remove_dir_all(&root);
            Report {
                has_theme: sources.files.contains_key("code/theme.rs"),
                has_state: sources.files.contains_key("code/state.rs"),
            }
        }

        fn assert_report(
            Report {
                has_theme,
                has_state,
            }: Report,
        ) -> Result<(), String> {
            if !has_theme {
                return Err("what the root re-exports is not recorded".to_owned());
            }
            if has_state {
                return Err("no island uses the state".to_owned());
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.stale-assets-warning+4/test]
    #[test]
    fn manifests_record_what_islands_depend_on() -> Result<(), String> {
        const FILES: [(&str, &str); 11] = [
            (
                "Cargo.toml",
                "[package]\nname = \"demo\"\n[lib]\ncrate-type = [\"cdylib\"]\n",
            ),
            ("src/lib.rs", ""),
            (
                "src/islands/counter.rs",
                "use crate::{labels::TITLE, db::Pool};",
            ),
            ("src/islands/queries.rs", ""),
            ("src/labels.rs", "pub const TITLE: &str = \"T\";"),
            ("src/db.rs", ""),
            ("src/state.rs", ""),
            ("js_islands/Chart.ts", "import \"../lib/axis\";"),
            ("js_islands/Chart.test.ts", ""),
            ("lib/axis.ts", "axis"),
            ("lib/unused.ts", ""),
        ];

        struct Report {
            sources: ClientSources,
        }

        fn produce() -> Report {
            let root = std::env::temp_dir().join(format!("frosh-sources-{}", std::process::id()));
            for (file, text) in FILES {
                let file = root.join(file);
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                fs::write(file, text).unwrap();
            }
            let config = BuildConfig {
                out_dir: root.join("build/web"),
                ..BuildConfig::for_project(&root)
            };
            fs::create_dir_all(&config.out_dir).unwrap();
            let mut plan = plan_build_commands(&config, None).unwrap();
            plan.wasm = root.join("demo.wasm");
            // The browser gets neither `db` nor `queries`, but it does get `state`.
            let compiled = ["lib", "islands/counter", "labels", "state"];
            let compiled = compiled.map(|name| root.join(format!("src/{name}.rs")));
            let compiled = compiled.map(|file| file.display().to_string()).join(" ");
            fs::write(root.join("demo.d"), format!("demo.wasm: {compiled}\n")).unwrap();
            let scripts = ["js_islands/Chart.ts", "lib/axis.ts"].map(|file| root.join(file));
            let scripts = scripts.map(|file| fs::canonicalize(file).unwrap()).into();
            let sources = client_sources(&config, &plan, &scripts).unwrap();
            let _ = fs::remove_dir_all(&root);
            Report { sources }
        }

        fn assert_report(Report { sources }: Report) -> Result<(), String> {
            let depends_on = [
                ("js_islands/Chart.ts", true),
                ("lib/axis.ts", true),
                ("src/islands/counter.rs", true),
                ("src/islands/queries.rs", false),
                ("src/labels.rs", true),
            ];
            let expected = depends_on.map(|(file, is_used)| {
                let text = FILES.iter().find(|(name, _)| *name == file);
                let fingerprint = source_fingerprint(text.map_or("", |file| file.1).as_bytes());
                (file.to_owned(), is_used.then_some(fingerprint))
            });
            let expected = ClientSources {
                project: "../..".to_owned(),
                files: expected.into(),
            };
            if sources != expected {
                return Err(format!("the manifest names {sources:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
