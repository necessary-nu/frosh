use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use tracing::subscriber::NoSubscriber;

/// Nothing else notices that a server came from plain `cargo build`: Cargo
/// reuses the build script result of an earlier `cargo check` or `cargo test`,
/// and with it the script's permission to go on.
// [spec:frosh:req:cli.stale-assets-warning]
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
    let built = match fs::metadata(manifest).and_then(|meta| meta.modified()) {
        Ok(built) => built,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Some(format!(
                "{shown} does not exist, so islands will not start. Build the app with `frosh \
                 build` or `frosh dev`, not `cargo build`, and start it in the project directory"
            ));
        }
        Err(err) => return Some(format!("{shown}: {err}, so islands will not start")),
    };
    let project = manifest.parent()?.parent()?;
    let (edited, source) = newest_island_source(project)?;
    (edited > built).then(|| {
        format!(
            "the islands in {shown} are out of date: {} was edited after they were built. Build \
             the app with `frosh build` or `frosh dev`, not `cargo build`",
            source.display()
        )
    })
}

fn newest_island_source(project: &Path) -> Option<(SystemTime, PathBuf)> {
    let mut newest: Option<(SystemTime, PathBuf)> = None;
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
            } else if holds_islands
                && is_island_source(&path)
                && let Ok(edited) = entry.metadata().and_then(|meta| meta.modified())
                && newest.as_ref().is_none_or(|(latest, _)| edited > *latest)
            {
                newest = Some((edited, path));
            }
        }
    }
    newest
}

fn is_island_source(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ["rs", "js", "mjs", "ts", "tsx", "jsx"].contains(&ext))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, SystemTime};

    use tracing::field::{Field, Visit};
    use tracing::span;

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

    // [spec:frosh:req:cli.stale-assets-warning/test]
    #[test]
    fn missing_or_old_client_assets_are_reported() -> Result<(), String> {
        struct Report {
            missing: String,
            current: String,
            route_edited: String,
            edited: Vec<(&'static str, String)>,
        }

        fn produce() -> Report {
            let project: PathBuf =
                std::env::temp_dir().join(format!("frosh_client_build_{}", std::process::id()));
            let _ = fs::remove_dir_all(&project);
            let manifest = project.join("dist/frosh-assets.json");
            let missing = log_of_loading(&manifest);

            let built = SystemTime::now() - Duration::from_secs(60);
            let write = |file: &str, contents: &str, modified: SystemTime| {
                let path = project.join(file);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(&path, contents).unwrap();
                let file = fs::File::options().write(true).open(&path).unwrap();
                file.set_modified(modified).unwrap();
            };
            let sources = [
                "src/islands/counter.rs",
                "js_islands/charts/Chart.tsx",
                "src/routes/blog/_islands/like.rs",
            ];
            let before = built - Duration::from_secs(60);
            let after = built + Duration::from_secs(1);
            for source in sources {
                write(source, "", before);
            }
            write("dist/frosh-assets.json", "{\"entries\":{}}", built);
            let current = log_of_loading(&manifest);
            write("src/routes/blog/index.rs", "", after);
            write("src/islands/README.md", "", after);
            let route_edited = log_of_loading(&manifest);
            let edited = sources
                .map(|source| {
                    write(source, "", after);
                    let log = log_of_loading(&manifest);
                    write(source, "", before);
                    (source, log)
                })
                .to_vec();
            let _ = fs::remove_dir_all(&project);
            Report {
                missing,
                current,
                route_edited,
                edited,
            }
        }

        fn assert_report(
            Report {
                missing,
                current,
                route_edited,
                edited,
            }: Report,
        ) -> Result<(), String> {
            if !missing.contains("dist/frosh-assets.json does not exist") {
                return Err(format!("missing assets are not reported: {missing:?}"));
            }
            if !current.is_empty() || !route_edited.is_empty() {
                return Err(format!("a false warning: {current:?} {route_edited:?}"));
            }
            for (source, log) in edited {
                if !log.contains("out of date") || !log.contains(source) {
                    return Err(format!("an edit to {source} is not reported: {log:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }
}
