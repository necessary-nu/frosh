//! Records what the client was built from, for a starting app to compare.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{MAIN_SEPARATOR, Path, PathBuf};

use frosh_server::{island_files, source_fingerprint};

use crate::build::{BuildConfig, BuildPlan, sources_of};

/// The fingerprint of each source by its path from the output directory. A file
/// that has none is known, but the islands do not depend on what is in it.
pub(crate) type ClientSources = BTreeMap<String, Option<String>>;

/// Names a module only if the code of an island refers to it and Cargo compiled
/// it for the browser. Cargo compiles most of the crate for it, and a warning
/// about every edit to the app's state, say, would soon be ignored.
// [spec:frosh:req:cli.stale-assets-warning+1]
pub(crate) fn client_sources(config: &BuildConfig, plan: &BuildPlan) -> io::Result<ClientSources> {
    let project = fs::canonicalize(&config.project_dir)?;
    let out_dir = fs::canonicalize(&config.out_dir)?;
    let known = island_files(&project);
    let is_rust = |file: &&PathBuf| file.extension().is_some_and(|ext| ext == "rs");
    let rust = known.iter().filter(is_rust).cloned().collect();
    let mut used = frosh_build::modules_used_by(&project, rust);
    if let Ok(compiled) = sources_of(&plan.wasm) {
        let compiled = compiled
            .iter()
            .filter_map(|file| fs::canonicalize(file).ok());
        let compiled: BTreeSet<PathBuf> = compiled.collect();
        used.retain(|file| compiled.contains(file));
    }
    used.extend(frosh_build::js_island_sources(&project)?);

    let files: BTreeSet<&PathBuf> = known.iter().chain(&used).collect();
    let sources = files.into_iter().filter_map(|file| {
        let is_used = used.contains(&fs::canonicalize(file).ok()?);
        let fingerprint = is_used.then(|| Some(source_fingerprint(&fs::read(file).ok()?)));
        Some((relative_path(&out_dir, file), fingerprint.flatten()))
    });
    Ok(sources.collect())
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

    use frosh_server::source_fingerprint;

    use super::{ClientSources, client_sources};
    use crate::build::{BuildConfig, plan_build_commands};

    // [spec:frosh:req:cli.stale-assets-warning+1/test]
    #[test]
    fn manifests_record_what_islands_depend_on() -> Result<(), String> {
        const FILES: [(&str, &str); 11] = [
            ("Cargo.toml", "[package]\nname = \"demo\"\n"),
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
            let mut plan = plan_build_commands(&config, "demo", None).unwrap();
            plan.wasm = root.join("demo.wasm");
            // The browser gets neither `db` nor `queries`, but it does get `state`.
            let compiled = ["lib", "islands/counter", "labels", "state"];
            let compiled = compiled.map(|name| root.join(format!("src/{name}.rs")));
            let compiled = compiled.map(|file| file.display().to_string()).join(" ");
            fs::write(root.join("demo.d"), format!("demo.wasm: {compiled}\n")).unwrap();
            let sources = client_sources(&config, &plan).unwrap();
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
                (format!("../../{file}"), is_used.then_some(fingerprint))
            });
            if sources != ClientSources::from(expected) {
                return Err(format!("the manifest names {sources:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
