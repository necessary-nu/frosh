use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use frosh_core::serde_json::{self, Value};
use tracing::subscriber::NoSubscriber;

use crate::assets::content_hash;
use crate::boot::{RUNTIME_URL, glue_url};

/// Nothing else notices that a server came from plain `cargo build`: Cargo
/// reuses the build script result of an earlier `cargo check` or `cargo test`,
/// and with it the script's permission to go on.
// [spec:frosh:req:cli.stale-assets-warning+3]
pub(crate) fn warn_unless_current(manifest: &Path) {
    let Some(problem) = client_build_problem(manifest) else {
        return;
    };
    if tracing::dispatcher::get_default(|dispatch| dispatch.is::<NoSubscriber>()) {
        eprintln!("warning: {problem}");
    } else {
        tracing::warn!(target: "frosh::client_assets", "{problem}");
    }
}

fn client_build_problem(manifest: &Path) -> Option<String> {
    let shown = manifest.display();
    let contents = match fs::read(manifest) {
        Ok(contents) => contents,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Some(format!(
                "{shown} does not exist, so islands will not start. Build the app with `frosh \
                 build` or `frosh dev`, not `cargo build`, and start it in the project directory"
            ));
        }
        Err(err) => return Some(format!("{shown}: {err}, so islands will not start")),
    };
    let contents: Value = serde_json::from_slice(&contents).ok()?;
    if is_of_other_version(&contents) {
        return Some(format!(
            "another version of the frosh CLI built the client in {shown}, so islands will not \
             start. Install the CLI from the commit that Cargo.toml names for frosh, and build \
             the app again"
        ));
    }
    let (source, change) = changed_source(manifest, &contents)?;
    Some(format!(
        "the islands in {shown} are out of date: {} was {change} after they were built. Build \
         the app with `frosh build` or `frosh dev`, not `cargo build`",
        source.display()
    ))
}

/// Older ones gave the client the name of the app.
// [spec:frosh:req:cli.client-name]
fn is_of_other_version(contents: &Value) -> bool {
    let has = |url: &str| contents["entries"].get(url).is_some();
    has(RUNTIME_URL) && !has(&glue_url())
}

/// Compares contents, since dates tell little: a checkout renews them all.
fn changed_source(manifest: &Path, contents: &Value) -> Option<(PathBuf, &'static str)> {
    let dir = manifest.parent()?;
    let mut known = HashSet::new();
    for (path, built_from) in contents.get("sources")?.as_object()? {
        let path = join_lexically(dir, Path::new(path));
        // An app that runs where its sources are not has nothing to compare.
        if let Some(built_from) = built_from.as_str()
            && let Ok(source) = fs::read(&path)
            && source_fingerprint(&source) != built_from
        {
            return Some((path, "edited"));
        }
        known.insert(path);
    }
    let mut islands = island_files(dir.parent()?).into_iter();
    let new = islands.find(|path| !known.contains(path))?;
    Some((new, "added"))
}

/// A path to show, without the `dist/..` it would begin with.
fn join_lexically(dir: &Path, path: &Path) -> PathBuf {
    let mut joined = dir.to_path_buf();
    for part in path.components() {
        if part != Component::ParentDir || !joined.pop() {
            joined.push(part);
        }
    }
    joined
}

/// Stands for the code in a file. White space and lines that are only a comment
/// make no difference to it, as they make none to an island.
pub fn source_fingerprint(source: &[u8]) -> String {
    let source = String::from_utf8_lossy(source);
    let lines = source.lines().map(str::trim_start);
    let code = lines.filter(|line| !line.starts_with("//"));
    let code: String = code.flat_map(str::split_whitespace).collect();
    content_hash(code.as_bytes())
}

/// The files in an app's island folders that can hold an island, or a part of
/// one.
pub fn island_files(project: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![
        (project.join("islands"), true),
        (project.join("src/islands"), true),
        (project.join("js_islands"), true),
        (project.join("routes"), false),
        (project.join("src/routes"), false),
    ];
    while let Some((dir, holds_islands)) = pending.pop() {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                let holds_islands = holds_islands || entry.file_name() == "_islands";
                pending.push((path, holds_islands));
            } else if holds_islands && is_island_source(&path) {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

fn is_island_source(path: &Path) -> bool {
    let extension = path.extension().and_then(|ext| ext.to_str());
    let name = path.file_name().and_then(|name| name.to_str());
    let (Some(extension), Some(name)) = (extension, name) else {
        return false;
    };
    let is_other_script = name.starts_with(['_', '.'])
        || [".test.", ".spec.", ".d.ts"]
            .iter()
            .any(|mark| name.contains(mark));
    extension == "rs"
        || (["js", "mjs", "ts", "tsx", "jsx"].contains(&extension) && !is_other_script)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    use frosh_core::serde_json::json;
    use tracing::field::{Field, Visit};
    use tracing::span;

    use super::source_fingerprint;
    use crate::ClientBootConfig;

    #[derive(Clone, Default)]
    struct Log(Arc<Mutex<Vec<String>>>);

    impl Visit for Log {
        fn record_debug(&mut self, _field: &Field, value: &dyn std::fmt::Debug) {
            self.0.lock().unwrap().push(format!("{value:?}"));
        }
    }

    impl tracing::Subscriber for Log {
        fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _span: &span::Attributes<'_>) -> span::Id {
            span::Id::from_u64(1)
        }
        fn record(&self, _span: &span::Id, _values: &span::Record<'_>) {}
        fn record_follows_from(&self, _span: &span::Id, _follows: &span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            event.record(&mut self.clone());
        }
        fn enter(&self, _span: &span::Id) {}
        fn exit(&self, _span: &span::Id) {}
    }

    fn log_of_loading(manifest: &Path) -> String {
        let log = Log::default();
        tracing::subscriber::with_default(log.clone(), || {
            ClientBootConfig::from_build_manifest(manifest).is_ok()
        });
        log.0.lock().unwrap().join("\n")
    }

    // [spec:frosh:req:cli.stale-assets-warning+3/test]
    #[test]
    fn missing_or_old_client_assets_are_reported() -> Result<(), String> {
        struct Report {
            missing: String,
            logs: Vec<(&'static str, String)>,
        }

        /// What happens to an app after its client was built, and what of it the
        /// warning has to name.
        const EDITS: [(&str, &str, Option<&str>); 11] = [
            ("src/islands/counter.rs", "fn a() {}\n", None),
            ("src/islands/counter.rs", "// New.\n  fn  a()\n{ }", None),
            ("src/islands/counter.rs", "fn b() {}", Some("edited")),
            ("src/shared.rs", "fn c() {}", Some("edited")),
            ("../words/src/lib.rs", "fn w() {}", Some("edited")),
            ("../words/src/lib.rs", "// Shared.\nfn shared() {}", None),
            ("src/islands/server_side.rs", "fn d() {}", None),
            ("src/routes/blog/index.rs", "fn e() {}", None),
            ("src/routes/blog/_islands/like.rs", "", Some("added")),
            ("js_islands/charts/Chart.tsx", "", Some("added")),
            ("js_islands/charts/Chart.test.tsx", "", None),
        ];

        fn produce() -> Report {
            let root: PathBuf =
                std::env::temp_dir().join(format!("frosh_client_build_{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            let project = root.join("app");
            let manifest = project.join("dist/frosh-assets.json");
            fs::create_dir_all(&project).unwrap();
            let missing = log_of_loading(&manifest);

            let write = |file: &str, contents: &str| {
                let path = project.join(file);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, contents).unwrap();
            };
            let island = source_fingerprint(b"fn a() {}");
            let shared = source_fingerprint(b"fn shared() {}");
            let manifest_json = json!({
                "entries": {},
                "sources": {
                    "../src/islands/counter.rs": island,
                    "../src/islands/server_side.rs": null,
                    "../src/shared.rs": shared,
                    "../src/gone.rs": shared,
                    "../../words/src/lib.rs": shared,
                },
            });
            write("dist/frosh-assets.json", &manifest_json.to_string());
            let logs = EDITS.map(|(file, contents, _)| {
                write("src/islands/counter.rs", "fn a() {}");
                write("src/islands/server_side.rs", "");
                write("src/shared.rs", "fn shared() {}");
                write("../words/src/lib.rs", "fn shared() {}");
                write(file, contents);
                let log = log_of_loading(&manifest);
                fs::remove_file(project.join(file)).unwrap();
                (file, log)
            });
            let _ = fs::remove_dir_all(&root);
            Report {
                missing,
                logs: logs.into(),
            }
        }

        fn assert_report(Report { missing, logs }: Report) -> Result<(), String> {
            if !missing.contains("dist/frosh-assets.json does not exist") {
                return Err(format!("missing assets are not reported: {missing:?}"));
            }
            for ((file, log), (_, contents, change)) in logs.iter().zip(EDITS) {
                let is_right = match change {
                    None => log.is_empty(),
                    Some(change) => {
                        let file = file.trim_start_matches("../");
                        log.contains(&format!("{file} was {change}"))
                    }
                };
                if !is_right || log.contains("dist/..") {
                    return Err(format!("{contents:?} in {file} gave {log:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.client-name/test]
    #[test]
    fn clients_of_an_older_cli_are_reported() -> Result<(), String> {
        struct Report {
            older: String,
            current: String,
        }

        fn produce() -> Report {
            let name = format!("frosh_client_name_{}.json", std::process::id());
            let manifest = std::env::temp_dir().join(name);
            let log = |glue: &str| {
                let entries = json!({ "/_frosh/runtime.js": {}, glue: {} });
                fs::write(&manifest, json!({ "entries": entries }).to_string()).unwrap();
                log_of_loading(&manifest)
            };
            let report = Report {
                older: log("/_frosh/shop.js"),
                current: log("/_frosh/client.js"),
            };
            let _ = fs::remove_file(&manifest);
            report
        }

        fn assert_report(Report { older, current }: Report) -> Result<(), String> {
            if !older.contains("another version of the frosh CLI") {
                return Err(format!("nothing says why no island starts: {older:?}"));
            }
            if !current.is_empty() {
                return Err(format!("a warning about a good client: {current:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
