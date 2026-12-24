//! Finds the edits that concern an app under `frosh dev`.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Write};
use std::mem;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, SystemTime};

use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use walkdir::WalkDir;

use crate::build::resolve_path;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ChangeKind {
    Static,
    /// Cargo knows what was built from the file.
    Cargo,
    /// Anything a bundler or the server may read without Cargo knowing.
    Other,
}

/// Whatever is in these was put there for the app, even if git ignores it.
const SOURCE_DIRS: [&str; 7] = [
    "src",
    "routes",
    "islands",
    "js_islands",
    "assets",
    "static",
    "public",
];

/// Takes a path in the project relative to it, and any other as absolute.
pub(crate) fn classify(path: &Path) -> ChangeKind {
    let first = path.iter().next().and_then(OsStr::to_str);
    let name = path.file_name().and_then(OsStr::to_str);
    if matches!(first, Some("static" | "public")) {
        ChangeKind::Static
    } else if path.extension().is_some_and(|ext| ext == "rs")
        || matches!(name, Some("Cargo.toml" | "Cargo.lock"))
        || first == Some(".cargo")
    {
        ChangeKind::Cargo
    } else {
        ChangeKind::Other
    }
}

/// Whether builds and editors, and not people, write what is at `path`, which
/// is relative to the project.
pub(crate) fn is_byproduct(path: &Path) -> bool {
    let mut names = path.iter().filter_map(OsStr::to_str).peekable();
    let is_source = names.peek().is_some_and(|dir| SOURCE_DIRS.contains(dir));
    names.any(|name| {
        matches!(name, ".git" | "node_modules" | ".DS_Store")
            || name.ends_with(".swp")
            || name.ends_with('~')
            // In a source directory these are a route or a vendored library.
            || (!is_source && matches!(name, "target" | "dist"))
    })
}

type Stamp = (u64, SystemTime);

fn stamp(meta: &fs::Metadata) -> Stamp {
    let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
    (meta.len(), modified)
}

/// The size and date of every file there is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Snapshot(BTreeMap<PathBuf, Stamp>);

impl Snapshot {
    /// The files below `root` that `keep` accepts, relative to it. What cannot
    /// be read, or vanishes during the scan, is left out.
    pub(crate) fn below(root: &Path, keep: impl Fn(&Path) -> bool) -> Self {
        let relative = |path: &Path| path.strip_prefix(root).unwrap_or(path).to_path_buf();
        let files = WalkDir::new(root)
            .follow_links(true)
            .into_iter()
            .filter_entry(|entry| entry.depth() == 0 || keep(&relative(entry.path())))
            .flatten()
            .filter(|entry| entry.file_type().is_file())
            .filter_map(|entry| {
                let stamp = stamp(&entry.metadata().ok()?);
                Some((relative(entry.path()), stamp))
            });
        Self(files.collect())
    }

    pub(crate) fn differences(&self, next: &Self) -> Vec<PathBuf> {
        let paths: BTreeSet<_> = self.0.keys().chain(next.0.keys()).collect();
        let changed = paths
            .into_iter()
            .filter(|path| self.0.get(*path) != next.0.get(*path));
        changed.cloned().collect()
    }
}

type Watching = (RecommendedWatcher, mpsc::Receiver<notify::Result<Event>>);

/// Finds the edits made since it was created or last asked. An event only tells
/// it when to look. What changed is always read from disk: editors create files
/// they delete at once, and no event tells of an edit made before it was asked
/// for.
pub(crate) struct SourceWatch {
    project: PathBuf,
    /// Directories that builds write to, wherever Cargo was told to put them.
    outputs: Vec<PathBuf>,
    /// The files elsewhere that the app is built from, or would be if they were
    /// there.
    outside: BTreeSet<PathBuf>,
    interval: Duration,
    seen: Snapshot,
    /// `None` where the platform cannot tell, so that looking has to do.
    watching: Option<Watching>,
}

impl SourceWatch {
    pub(crate) fn start(
        project_dir: &Path,
        outputs: &BTreeSet<PathBuf>,
        interval: Duration,
    ) -> io::Result<Self> {
        let project = fs::canonicalize(project_dir)?;
        let mut watch = Self {
            outputs: Vec::new(),
            watching: start_watching(&project, &BTreeSet::new()),
            project,
            outside: BTreeSet::new(),
            interval,
            seen: Snapshot::default(),
        };
        watch.leave_out(outputs);
        watch.seen = watch.capture();
        Ok(watch)
    }

    /// Takes no file in `outputs` for a source from now on.
    // [spec:frosh:req:cli.dev-outputs]
    pub(crate) fn leave_out(&mut self, outputs: &BTreeSet<PathBuf>) {
        let outputs = outputs.iter().filter_map(|dir| resolve_path(dir).ok());
        self.outputs = outputs
            .filter(|dir| !self.project.starts_with(dir))
            .collect();
        let mut seen = mem::take(&mut self.seen);
        seen.0
            .retain(|file, _| !self.is_output(&self.project.join(file)));
        self.seen = seen;
    }

    /// Also finds edits to `outside`, and files of it that appear. A build that
    /// began at `since` read those there were, so one that is newer has been edited.
    // [spec:frosh:req:cli.smart-dev-watcher+12]
    pub(crate) fn follow(&mut self, outside: BTreeSet<PathBuf>, since: SystemTime) {
        let outside: BTreeSet<PathBuf> = outside
            .into_iter()
            .filter_map(|file| resolve_path(&file).ok())
            .filter(|file| !file.starts_with(&self.project) && !self.is_output(file))
            .collect();
        if outside == self.outside {
            return;
        }
        for file in outside.difference(&self.outside) {
            let stamp = fs::metadata(file).map(|meta| stamp(&meta));
            if let Ok(stamp) = stamp
                && stamp.1 <= since
            {
                self.seen.0.insert(file.clone(), stamp);
            }
        }
        for file in self.outside.difference(&outside) {
            self.seen.0.remove(file);
        }
        self.outside = outside;
        self.watching = start_watching(&self.project, &self.outside);
    }

    // [spec:frosh:req:cli.smart-dev-watcher+12]
    pub(crate) fn next_changes(&mut self) -> Vec<PathBuf> {
        loop {
            if self.seen == self.capture() {
                self.wait();
                continue;
            }
            // An editor saves several files one after another.
            thread::sleep(self.interval);
            let found = self.capture();
            let mut changed = self.seen.differences(&found);
            self.seen = found;
            // What the app itself writes, such as a database, must not pass for
            // an edit: the page would reload and have the app write again.
            let ignored = git_ignored(&self.project, &changed).unwrap_or_default();
            changed.retain(|path| !ignored.contains(path));
            if !changed.is_empty() {
                return changed;
            }
        }
    }

    fn is_output(&self, path: &Path) -> bool {
        self.outputs.iter().any(|dir| path.starts_with(dir))
    }

    fn capture(&self) -> Snapshot {
        let mut files = Snapshot::below(&self.project, |path| {
            !is_byproduct(path) && !self.is_output(&self.project.join(path))
        });
        for file in &self.outside {
            if let Ok(meta) = fs::metadata(file) {
                files.0.insert(file.clone(), stamp(&meta));
            }
        }
        files
    }

    /// Returns when it may be worth looking again.
    fn wait(&self) {
        let Some((_, events)) = &self.watching else {
            return thread::sleep(self.interval);
        };
        let concerns = |path: &PathBuf| match path.strip_prefix(&self.project) {
            Ok(path) => !is_byproduct(path) && !self.is_output(&self.project.join(path)),
            Err(_) => true,
        };
        // A directory above the project can be the whole disk, which nobody wants to
        // watch for a file that may never come.
        let awaited: Vec<_> = self.outside.iter().filter(|file| !file.is_file()).collect();
        loop {
            let event = match events.recv_timeout(Duration::from_secs(1)) {
                Ok(event) => event,
                Err(RecvTimeoutError::Timeout) => {
                    if awaited.iter().any(|file| file.is_file()) {
                        return;
                    }
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => return thread::sleep(self.interval),
            };
            let paths = event.map(|event| event.paths).unwrap_or_default();
            // An event without a path stands for some that were lost.
            if paths.is_empty() || paths.iter().any(concerns) {
                // One look finds what all of these tell of.
                while events.try_recv().is_ok() {}
                return;
            }
        }
    }
}

fn start_watching(project: &Path, outside: &BTreeSet<PathBuf>) -> Option<Watching> {
    let (tx, rx) = mpsc::channel();
    let mut watcher = notify::recommended_watcher(tx).ok()?;
    watcher.watch(project, RecursiveMode::Recursive).ok()?;
    let files = outside.iter().filter(|file| file.is_file());
    let dirs: BTreeSet<&Path> = files.filter_map(|file| file.parent()).collect();
    for dir in dirs {
        watcher.watch(dir, RecursiveMode::NonRecursive).ok()?;
    }
    Some((watcher, rx))
}

/// The paths git ignores, except for generated sources and `.env` files, which
/// are ignored for their secrets.
fn git_ignored(project: &Path, paths: &[PathBuf]) -> io::Result<HashSet<PathBuf>> {
    let unknown = paths.iter().filter(|path| {
        let top = path
            .iter()
            .next()
            .and_then(OsStr::to_str)
            .unwrap_or_default();
        // Git refuses a path outside the repository, and with it all others.
        path.is_relative() && !SOURCE_DIRS.contains(&top) && !top.starts_with(".env")
    });
    let mut query = Vec::new();
    for path in unknown {
        query.extend_from_slice(path.as_os_str().as_encoded_bytes());
        query.push(0);
    }
    if query.is_empty() {
        return Ok(HashSet::new());
    }
    let mut git = Command::new("git")
        .args(["check-ignore", "-z", "--stdin"])
        .current_dir(project)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let stdin = git.stdin.take();
    let output = thread::scope(|scope| {
        // Git answers before it has read everything, and waits for a reader.
        scope.spawn(|| stdin.map(|mut stdin| stdin.write_all(&query)));
        git.wait_with_output()
    })?;
    let ignored = output.stdout.split(|byte| *byte == 0);
    Ok(ignored
        .map(|path| PathBuf::from(String::from_utf8_lossy(path).into_owned()))
        .collect())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, SystemTime};

    use super::{ChangeKind, SourceWatch, classify};

    const DEBOUNCE: Duration = Duration::from_millis(20);

    fn write(file: &Path, text: &str) {
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }

    fn temp_project() -> PathBuf {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("frosh_watch_{}_{id}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        write(&root.join("src/lib.rs"), "");
        write(&root.join("static/app.css"), "body{}");
        fs::canonicalize(root).unwrap()
    }

    // [spec:frosh:req:cli.smart-dev-watcher+12/test]
    #[test]
    fn watches_find_edits_made_before_they_are_asked() -> Result<(), String> {
        struct Report {
            from_events: Option<Vec<PathBuf>>,
            from_polling: Option<Vec<PathBuf>>,
        }

        fn changes(polling: bool) -> Option<Vec<PathBuf>> {
            let root = temp_project();
            let mut watch = SourceWatch::start(&root, &BTreeSet::new(), DEBOUNCE).unwrap();
            if polling {
                watch.watching = None;
            }
            fs::create_dir_all(root.join("dist")).unwrap();
            fs::write(root.join("dist/page"), "ignored").unwrap();
            fs::write(root.join("src/4913"), "an editor's probe").unwrap();
            fs::remove_file(root.join("src/4913")).unwrap();
            fs::write(root.join("static/app.css"), "a{color:red}").unwrap();
            fs::write(root.join("src/new.rs"), "").unwrap();
            fs::remove_file(root.join("src/lib.rs")).unwrap();

            let (tx, rx) = mpsc::channel();
            thread::spawn(move || tx.send(watch.next_changes()));
            let changes = rx.recv_timeout(Duration::from_secs(30)).ok();
            let _ = fs::remove_dir_all(&root);
            changes
        }

        fn produce() -> Report {
            Report {
                from_events: changes(false),
                from_polling: changes(true),
            }
        }

        fn assert_report(
            Report {
                from_events,
                from_polling,
            }: Report,
        ) -> Result<(), String> {
            let expected = ["src/lib.rs", "src/new.rs", "static/app.css"];
            for changes in [from_events, from_polling] {
                let changes = changes.ok_or("the watch never noticed")?;
                if changes != expected.map(PathBuf::from) {
                    return Err(format!("noticed {changes:?}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.smart-dev-watcher+12/test]
    #[test]
    fn every_source_is_watched_and_no_output() -> Result<(), String> {
        struct Report {
            root: PathBuf,
            changes: Vec<PathBuf>,
            kinds: Vec<ChangeKind>,
            edited_while_building: Vec<PathBuf>,
        }

        fn produce() -> Report {
            let root = temp_project();
            let app = root.join("app");
            let shared = root.join("shared/src/lib.rs");
            for file in [
                "app/src/lib.rs",
                "shared/src/lib.rs",
                "shared/icon.ts",
                "shared/deno.json",
                "shared/notes.md",
            ] {
                write(&root.join(file), "");
            }
            let outputs = BTreeSet::from([app.join("build"), app.join("dist")]);
            let mut watch = SourceWatch::start(&app, &outputs, DEBOUNCE).unwrap();
            let read = [
                shared.clone(),
                root.join("shared/icon.ts"),
                root.join("shared/deno.json"),
                app.join("src/lib.rs"),
                app.join("build/generated.rs"),
                root.join("shared/gone.rs"),
            ];
            watch.follow(BTreeSet::from(read), SystemTime::now());
            for file in [
                "app/build/debug/app",
                "app/dist/page",
                "app/tools/target/output",
                "app/src/node_modules/x.js",
                "shared/notes.md",
                "shared/icon.ts",
                "shared/deno.json",
                "app/Cargo.lock",
                "app/src/routes/dist/index.rs",
                "app/static/target/vendor.css",
                "app/static/app.css~",
                "app/public/a logo.svg",
                "shared/src/lib.rs",
            ] {
                write(&root.join(file), "edited");
            }
            let changes = watch.next_changes();

            let late = root.join("late.rs");
            let build_began = SystemTime::now() - Duration::from_secs(1);
            write(&late, "");
            watch.follow(BTreeSet::from([shared.clone(), late]), build_began);
            fs::remove_file(shared).unwrap();
            write(&root.join("shared/icon.ts"), "no longer a source");
            let edited_while_building = watch.next_changes();
            let _ = fs::remove_dir_all(&root);
            Report {
                kinds: changes.iter().map(|path| classify(path)).collect(),
                root,
                changes,
                edited_while_building,
            }
        }

        fn assert_report(
            Report {
                root,
                changes,
                kinds,
                edited_while_building,
            }: Report,
        ) -> Result<(), String> {
            let expected = [
                (root.join("shared/deno.json"), ChangeKind::Other),
                (root.join("shared/icon.ts"), ChangeKind::Other),
                (root.join("shared/src/lib.rs"), ChangeKind::Cargo),
                ("Cargo.lock".into(), ChangeKind::Cargo),
                ("public/a logo.svg".into(), ChangeKind::Static),
                ("src/routes/dist/index.rs".into(), ChangeKind::Cargo),
                ("static/target/vendor.css".into(), ChangeKind::Static),
            ];
            let found: Vec<_> = changes.into_iter().zip(kinds).collect();
            if found != expected {
                return Err(format!("the edits are {found:?}"));
            }
            if edited_while_building != [root.join("late.rs"), root.join("shared/src/lib.rs")] {
                return Err(format!("after a build: {edited_while_building:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.smart-dev-watcher+12/test]
    #[test]
    fn a_file_that_is_awaited_can_appear() -> Result<(), String> {
        struct Report {
            root: PathBuf,
            changes: Option<Vec<PathBuf>>,
        }

        fn produce() -> Report {
            let root = temp_project();
            write(&root.join("app/src/lib.rs"), "");
            let mut watch =
                SourceWatch::start(&root.join("app"), &BTreeSet::new(), DEBOUNCE).unwrap();
            write(&root.join("maps/imports.json"), "");
            let awaited = ["deno.json", "none/deno.json", "maps/imports.json"];
            let awaited = awaited.map(|file| root.join(file));
            watch.follow(awaited.into(), SystemTime::now());
            let (tx, rx) = mpsc::channel();
            thread::spawn(move || tx.send(watch.next_changes()));
            // It has begun to wait by then.
            thread::sleep(Duration::from_millis(200));
            write(&root.join("package.json"), "nobody waits for this");
            write(&root.join("deno.json"), "{}");
            write(&root.join("maps/imports.json"), "{}");
            let changes = rx.recv_timeout(Duration::from_secs(10)).ok();
            let _ = fs::remove_dir_all(&root);
            Report { root, changes }
        }

        fn assert_report(Report { root, changes }: Report) -> Result<(), String> {
            let changes = changes.ok_or("the watch never noticed the new file")?;
            if changes != ["deno.json", "maps/imports.json"].map(|file| root.join(file)) {
                return Err(format!("the edits are {changes:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.smart-dev-watcher+12/test]
    #[test]
    fn files_the_app_writes_are_no_edits() -> Result<(), String> {
        struct Report {
            in_repository: Vec<PathBuf>,
            elsewhere: Vec<PathBuf>,
        }

        fn changes(ignore_rules: Option<&str>) -> Vec<PathBuf> {
            let root = temp_project();
            if let Some(rules) = ignore_rules {
                fs::write(root.join(".gitignore"), rules).unwrap();
                let git = Command::new("git").arg("init").current_dir(&root).output();
                assert!(git.unwrap().status.success());
            }
            let mut watch = SourceWatch::start(&root, &BTreeSet::new(), DEBOUNCE).unwrap();
            fs::create_dir(root.join("data")).unwrap();
            fs::create_dir(root.join("assets")).unwrap();
            for file in [
                "data/visits.db",
                ".env",
                "notes.md",
                "assets/generated.scss",
                "static/generated.css",
            ] {
                fs::write(root.join(file), "").unwrap();
            }
            let changes = watch.next_changes();
            let _ = fs::remove_dir_all(&root);
            changes
        }

        fn produce() -> Report {
            Report {
                in_repository: changes(Some("*.db\n.env\ngenerated.*\n")),
                elsewhere: changes(None),
            }
        }

        fn assert_report(
            Report {
                in_repository,
                elsewhere,
            }: Report,
        ) -> Result<(), String> {
            let edits = [
                ".env",
                "assets/generated.scss",
                "notes.md",
                "static/generated.css",
            ];
            if in_repository != edits.map(PathBuf::from) {
                return Err(format!("with git, the edits are {in_repository:?}"));
            }
            if elsewhere.len() != edits.len() + 1 {
                return Err(format!("without git, the edits are {elsewhere:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
