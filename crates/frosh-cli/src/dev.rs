use std::collections::{BTreeMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use frosh_server::PAGE_VERSION_FILE_ENV;
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use walkdir::WalkDir;

use crate::build::{
    BuildConfig, BuildPlan, CommandRunner, CommandSpec, check_out_dir, confirm_client,
    detect_package_name, package_client, plan_build_commands, sync_generated_routes_module,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ChangeKind {
    Ignored,
    Static,
    Rust,
    /// Anything a bundler or the server may read without Cargo knowing.
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DevReaction {
    Noop,
    ReloadedStatic,
    RestartedServer,
    RebuiltClient,
}

pub trait ServerProcess {
    fn start(&mut self, spec: &CommandSpec) -> io::Result<()>;
    fn stop(&mut self) -> io::Result<()>;
}

#[derive(Default)]
pub struct ChildServerProcess {
    child: Option<Child>,
}

impl ServerProcess for ChildServerProcess {
    fn start(&mut self, spec: &CommandSpec) -> io::Result<()> {
        let child = Command::new(&spec.program)
            .args(&spec.args)
            .current_dir(&spec.cwd)
            .envs(&spec.env)
            .spawn()?;
        self.child = Some(child);
        Ok(())
    }

    fn stop(&mut self) -> io::Result<()> {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        Ok(())
    }
}

impl Drop for ChildServerProcess {
    fn drop(&mut self) {
        let _ = self.stop();
    }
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

fn is_ignored_component(name: &str) -> bool {
    matches!(name, "target" | "dist" | ".git" | "node_modules")
        || name.ends_with(".swp")
        || name.ends_with('~')
        || name == ".DS_Store"
}

pub fn classify_path(project_dir: &Path, path: &Path) -> ChangeKind {
    let rel = path.strip_prefix(project_dir).unwrap_or(path);
    let parts: Vec<&str> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(os) => os.to_str(),
            _ => None,
        })
        .collect();

    if parts.is_empty() || parts.iter().any(|p| is_ignored_component(p)) {
        ChangeKind::Ignored
    } else if matches!(parts[0], "static" | "public") {
        ChangeKind::Static
    } else if path.extension().is_some_and(|ext| ext == "rs") {
        ChangeKind::Rust
    } else {
        ChangeKind::Other
    }
}

pub fn classify_batch(project_dir: &Path, paths: &[PathBuf]) -> ChangeKind {
    paths
        .iter()
        .map(|p| classify_path(project_dir, p))
        .max()
        .unwrap_or(ChangeKind::Ignored)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DirSnapshot {
    files: BTreeMap<PathBuf, (u64, SystemTime)>,
}

impl DirSnapshot {
    /// What cannot be read, or vanishes during the scan, is left out.
    pub fn capture(root: &Path) -> Self {
        let entries = WalkDir::new(root)
            .follow_links(true)
            .into_iter()
            .filter_entry(|entry| {
                let name = entry.file_name().to_str();
                entry.depth() == 0 || !name.is_some_and(is_ignored_component)
            });
        let files = entries
            .flatten()
            .filter(|entry| entry.file_type().is_file())
            .filter_map(|entry| {
                let meta = entry.metadata().ok()?;
                let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                let path = entry.path().strip_prefix(root).ok()?;
                Some((path.to_path_buf(), (meta.len(), modified)))
            })
            .collect();
        Self { files }
    }

    pub fn diff(&self, next: &Self) -> Vec<PathBuf> {
        let mut changed = Vec::new();
        for (path, meta) in &next.files {
            if self.files.get(path) != Some(meta) {
                changed.push(path.clone());
            }
        }
        for path in self.files.keys() {
            if !next.files.contains_key(path) {
                changed.push(path.clone());
            }
        }
        changed.sort();
        changed
    }
}

#[derive(Clone, Debug)]
pub struct DevConfig {
    pub project_dir: PathBuf,
    pub out_dir: PathBuf,
    pub package_name: Option<String>,
    pub poll_interval: Duration,
}

impl DevConfig {
    pub fn for_project(project_dir: impl Into<PathBuf>) -> Self {
        let root = project_dir.into();
        Self {
            out_dir: root.join("dist"),
            project_dir: root,
            package_name: None,
            poll_interval: Duration::from_millis(200),
        }
    }
}

/// The file that tells the running server when its pages have gone out of date.
struct PageVersionFile(PathBuf);

impl PageVersionFile {
    // [spec:frosh:req:assets.dev-fingerprints]
    fn advance(&self) -> io::Result<()> {
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
        let version = now.map_err(io::Error::other)?.as_nanos().to_string();
        // The server may read it at any moment, and must not find half of it.
        let written = self.0.with_extension("new");
        fs::write(&written, version)?;
        fs::rename(written, &self.0)
    }
}

pub struct DevSession<'a, P: ServerProcess> {
    build: BuildConfig,
    plan: BuildPlan,
    runner: &'a dyn CommandRunner,
    server: P,
    page_version: PageVersionFile,
    /// The static files that pages of the current version show. A build script
    /// may write some, which are no news once the server has restarted.
    shown_static_files: [DirSnapshot; 2],
    /// When Cargo made the running binary, and the WASM the client assets were
    /// built from. `None` is out of date whatever Cargo says.
    running_server: Option<SystemTime>,
    packaged_wasm: Option<SystemTime>,
}

impl<'a, P: ServerProcess> DevSession<'a, P> {
    pub fn new(config: DevConfig, runner: &'a dyn CommandRunner, server: P) -> io::Result<Self> {
        let package_name = match config.package_name {
            Some(name) => name,
            None => detect_package_name(&config.project_dir)?,
        };
        let build = BuildConfig {
            out_dir: config.out_dir,
            ..BuildConfig::for_project(config.project_dir)
        }
        .absolute()?;
        check_out_dir(&build)?;
        let plan = plan_build_commands(&build, &package_name, None)?;
        Ok(Self {
            page_version: PageVersionFile(build.out_dir.join("page-version")),
            build,
            plan,
            runner,
            server,
            shown_static_files: Default::default(),
            running_server: None,
            packaged_wasm: None,
        })
    }

    pub fn initial_start(&mut self) -> io::Result<()> {
        self.rebuild()?;
        self.restart_server()
    }

    fn restart_server(&mut self) -> io::Result<()> {
        self.server.stop()?;
        // While no server runs, so that a page has the version of the server
        // that made it.
        self.shown_static_files = capture_static_files(&self.build.project_dir);
        self.page_version.advance()?;
        self.server.start(&CommandSpec {
            program: self.plan.server_binary.to_string_lossy().into_owned(),
            args: Vec::new(),
            cwd: self.build.project_dir.clone(),
            env: BTreeMap::from([(
                PAGE_VERSION_FILE_ENV.to_owned(),
                self.page_version.0.to_string_lossy().into_owned(),
            )]),
        })?;
        self.running_server = modified_at(&self.plan.server_binary);
        Ok(())
    }

    /// Builds what is out of date. Cargo is asked rather than the edited paths,
    /// since an island may use any module of the app.
    fn rebuild(&mut self) -> io::Result<DevReaction> {
        sync_generated_routes_module(&self.build.project_dir)?;
        // Both have to compile before the assets of the running server go.
        self.runner.run(&self.plan.compile_server)?;
        self.runner.run(&self.plan.compile_wasm)?;

        let wasm = modified_at(&self.plan.wasm);
        let is_packaged = wasm.is_some() && wasm == self.packaged_wasm;
        // The second fails when the output directory has been deleted.
        if !is_packaged || confirm_client(&self.build).is_err() {
            package_client(&self.build, &self.plan, self.runner)?;
            self.packaged_wasm = wasm;
            return Ok(DevReaction::RebuiltClient);
        }
        let server = modified_at(&self.plan.server_binary);
        if server.is_some() && server == self.running_server {
            return Ok(DevReaction::Noop);
        }
        Ok(DevReaction::RestartedServer)
    }

    // [spec:frosh:req:cli.smart-dev-watcher+3]
    pub fn handle_changes(&mut self, changed_paths: &[PathBuf]) -> io::Result<DevReaction> {
        let rebuilt = match classify_batch(&self.build.project_dir, changed_paths) {
            ChangeKind::Ignored => return Ok(DevReaction::Noop),
            ChangeKind::Static => Ok(DevReaction::Noop),
            ChangeKind::Rust => self.rebuild(),
            ChangeKind::Other => {
                self.packaged_wasm = None;
                self.rebuild()
            }
        };
        if matches!(
            rebuilt,
            Ok(DevReaction::RestartedServer | DevReaction::RebuiltClient)
        ) {
            self.restart_server()?;
            return rebuilt;
        }
        let static_files = capture_static_files(&self.build.project_dir);
        if static_files == self.shown_static_files {
            return rebuilt;
        }
        self.page_version.advance()?;
        self.shown_static_files = static_files;
        rebuilt.map(|_| DevReaction::ReloadedStatic)
    }
}

fn capture_static_files(project_dir: &Path) -> [DirSnapshot; 2] {
    ["static", "public"].map(|dir| DirSnapshot::capture(&project_dir.join(dir)))
}

fn modified_at(file: &Path) -> Option<SystemTime> {
    fs::metadata(file).and_then(|meta| meta.modified()).ok()
}

type WatchEvents = mpsc::Receiver<notify::Result<Event>>;

/// Finds the edits made since it was created or last asked.
struct ProjectWatch {
    root: PathBuf,
    interval: Duration,
    seen: DirSnapshot,
    /// Tells when to look, where the platform can. What changed is always
    /// read from disk: editors create files they delete at once, and an event
    /// does not say so.
    events: Option<(RecommendedWatcher, WatchEvents)>,
}

impl ProjectWatch {
    fn start(project_dir: &Path, interval: Duration) -> Self {
        let root = fs::canonicalize(project_dir).unwrap_or_else(|_| project_dir.to_path_buf());
        let (tx, rx) = mpsc::channel();
        let watcher = notify::recommended_watcher(tx).and_then(|mut watcher| {
            watcher.watch(&root, RecursiveMode::Recursive)?;
            Ok(watcher)
        });
        Self {
            seen: DirSnapshot::capture(&root),
            events: watcher.ok().map(|watcher| (watcher, rx)),
            root,
            interval,
        }
    }

    // [spec:frosh:req:cli.smart-dev-watcher+3]
    fn next_changes(&mut self) -> Vec<PathBuf> {
        loop {
            match &self.events {
                Some((_, events)) if wait_for_edits(&self.root, events, self.interval) => {}
                _ => thread::sleep(self.interval),
            }
            let found = DirSnapshot::capture(&self.root);
            let mut changed = self.seen.diff(&found);
            self.seen = found;
            // What the app itself writes, such as a database, must not pass for
            // an edit: the page would reload and have the app write again.
            let ignored = git_ignored(&self.root, &changed).unwrap_or_default();
            changed.retain(|path| !ignored.contains(path));
            if !changed.is_empty() {
                return changed;
            }
        }
    }
}

/// The paths git ignores, except for generated sources and `.env` files, which
/// are ignored for their secrets.
fn git_ignored(root: &Path, paths: &[PathBuf]) -> io::Result<HashSet<PathBuf>> {
    let unknown = paths.iter().filter(|path| {
        let top = path
            .iter()
            .next()
            .and_then(OsStr::to_str)
            .unwrap_or_default();
        !SOURCE_DIRS.contains(&top) && !top.starts_with(".env")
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
        .current_dir(root)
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

/// Returns once a burst of edits is over, or `false` if no event can come.
fn wait_for_edits(root: &Path, events: &WatchEvents, debounce: Duration) -> bool {
    let mut edited = false;
    while !edited {
        let Ok(event) = events.recv() else {
            return false;
        };
        let paths = event.map(|event| event.paths).unwrap_or_default();
        // An event without a path stands for some that were lost.
        edited = paths.is_empty()
            || paths
                .iter()
                .any(|path| classify_path(root, path) != ChangeKind::Ignored);
    }
    let deadline = Instant::now() + debounce;
    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        if events.recv_timeout(remaining).is_err() {
            break;
        }
    }
    true
}

pub fn run_dev_loop(config: DevConfig, runner: &dyn CommandRunner) -> io::Result<()> {
    // Before the build, which takes long enough to make edits in.
    let mut watch = ProjectWatch::start(&config.project_dir, config.poll_interval);
    let mut session = DevSession::new(config, runner, ChildServerProcess::default())?;
    session.initial_start()?;
    loop {
        let changed = watch.next_changes();
        if let Err(err) = session.handle_changes(&changed) {
            eprintln!("error: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::fs;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, SystemTime};

    use frosh_server::PAGE_VERSION_FILE_ENV;

    use super::{
        ChangeKind, DevConfig, DevReaction, DevSession, DirSnapshot, ProjectWatch, ServerProcess,
        classify_batch, classify_path, run_dev_loop,
    };
    use crate::build::{
        BuildConfig, BuildManifest, CommandRunner, CommandSpec, Workspace, cargo_metadata,
        run_build,
    };

    static DEV_TMP_SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_dev_project() -> PathBuf {
        let id = DEV_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("frosh_dev_test_{}_{}", std::process::id(), id));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("static")).unwrap();
        fs::create_dir_all(root.join("islands")).unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/lib.rs"), "").unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"live-demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        )
        .unwrap();
        fs::write(root.join("static/app.css"), "body{}").unwrap();
        root
    }

    #[derive(Default)]
    struct RecordingRunner {
        cmds: RefCell<Vec<CommandSpec>>,
    }

    impl CommandRunner for RecordingRunner {
        fn run(&self, spec: &CommandSpec) -> io::Result<()> {
            self.cmds.borrow_mut().push(spec.clone());
            Ok(())
        }
    }

    #[derive(Default)]
    struct FakeServer {
        running: Option<CommandSpec>,
        starts: usize,
    }

    impl ServerProcess for FakeServer {
        fn start(&mut self, spec: &CommandSpec) -> io::Result<()> {
            if self.running.is_some() {
                return Err(io::Error::other("the port is taken"));
            }
            self.running = Some(spec.clone());
            self.starts += 1;
            Ok(())
        }
        fn stop(&mut self) -> io::Result<()> {
            self.running = None;
            Ok(())
        }
    }

    // [spec:frosh:req:cli.smart-dev-watcher+3/test]
    #[test]
    fn dev_watcher_classifies_changes_and_minimizes_rebuilds() {
        let root = temp_dev_project();
        for (path, kind) in [
            ("static/app.css", ChangeKind::Static),
            ("islands/counter.rs", ChangeKind::Rust),
            ("src/routes/index.rs", ChangeKind::Rust),
            ("js_islands/Chart.tsx", ChangeKind::Other),
            ("assets/styles.scss", ChangeKind::Other),
            ("target/debug/app", ChangeKind::Ignored),
        ] {
            assert_eq!(classify_path(&root, &root.join(path)), kind, "{path}");
        }
        assert_eq!(
            classify_batch(
                &root,
                &[root.join("static/a.css"), root.join("islands/counter.rs")]
            ),
            ChangeKind::Rust
        );

        let snap1 = DirSnapshot::capture(&root);
        fs::write(root.join("static/new.css"), "h1{color:red}").unwrap();
        let snap2 = DirSnapshot::capture(&root);
        assert_eq!(snap1.diff(&snap2), vec![PathBuf::from("static/new.css")]);

        let runner = RecordingRunner::default();
        let cfg = DevConfig::for_project(&root);
        let mut session = DevSession::new(cfg, &runner, FakeServer::default()).unwrap();
        session.initial_start().unwrap();
        runner.cmds.borrow_mut().clear();

        fs::write(root.join("static/app.css"), "body{color:red}").unwrap();
        let r_static = session
            .handle_changes(&[root.join("static/app.css")])
            .unwrap();
        assert_eq!(r_static, DevReaction::ReloadedStatic);
        assert!(runner.cmds.borrow().is_empty());

        let r_other = session
            .handle_changes(&[root.join("assets/styles.scss")])
            .unwrap();
        assert_eq!(r_other, DevReaction::RebuiltClient);
        let commands = runner.cmds.borrow();
        assert_eq!(commands.len(), 3);
        assert_eq!(commands[0].args, vec!["build"]);
        assert!(
            commands[1]
                .args
                .contains(&"wasm32-unknown-unknown".to_owned())
        );
        assert_eq!(commands[2].program, "wasm-bindgen");

        assert_eq!(session.server.starts, 2);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn workspace_members_run_from_the_workspace_target() -> Result<(), String> {
        struct Report {
            target: PathBuf,
            binary: Option<PathBuf>,
            wasm: PathBuf,
        }

        fn produce() -> Report {
            let root = temp_dev_project();
            fs::write(
                root.join("Cargo.toml"),
                "[workspace]\nmembers = [\"apps/site\"]\n",
            )
            .unwrap();
            let member = root.join("apps/site");
            fs::create_dir_all(member.join("src")).unwrap();
            fs::write(member.join("src/lib.rs"), "").unwrap();
            fs::write(
                member.join("Cargo.toml"),
                "[package]\nname = \"site\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
            )
            .unwrap();
            let runner = RecordingRunner::default();
            let mut session = DevSession::new(
                DevConfig::for_project(&member),
                &runner,
                FakeServer::default(),
            )
            .unwrap();
            session.initial_start().unwrap();
            session
                .handle_changes(&[PathBuf::from("islands/counter.rs")])
                .unwrap();
            let server = session.server.running;
            let commands = runner.cmds.into_inner();
            let bindgen = commands.iter().rfind(|cmd| cmd.program == "wasm-bindgen");
            let target = Workspace::read(&mut cargo_metadata(&member))
                .unwrap()
                .target_dir;
            let _ = fs::remove_dir_all(&root);
            Report {
                target,
                binary: server.map(|spec| PathBuf::from(spec.program)),
                wasm: PathBuf::from(&bindgen.unwrap().args[0]),
            }
        }

        fn assert_report(
            Report {
                target,
                binary,
                wasm,
            }: Report,
        ) -> Result<(), String> {
            if binary != Some(target.join("debug/site")) {
                return Err(format!("started {binary:?}, not the one in {target:?}"));
            }
            if wasm != target.join("wasm32-unknown-unknown/debug/site.wasm") {
                return Err(format!("bundled {wasm:?}, not the one in {target:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    /// Stands in for Cargo and wasm-bindgen. Both crates are compiled from the
    /// shared module and the island, the server from the route as well, and an
    /// artifact is left alone unless its sources have changed. An island that
    /// `needs` a prop does not compile until the route has it.
    struct FakeCargo {
        root: PathBuf,
        builds: Cell<u64>,
        packaged: Cell<usize>,
    }

    impl FakeCargo {
        fn read(&self, path: &str) -> String {
            fs::read_to_string(self.root.join(path)).unwrap()
        }

        fn compile(&self, sources: &[&str], artifact: &str) -> io::Result<()> {
            let made: Vec<String> = sources.iter().map(|path| self.read(path)).collect();
            let made = made.join("+");
            let artifact = self.root.join(artifact);
            if fs::read_to_string(&artifact).is_ok_and(|previous| previous == made) {
                return Ok(());
            }
            // As a build script does with the app's SCSS.
            fs::write(self.root.join("static/styles.css"), "a{}")?;
            fs::create_dir_all(artifact.parent().unwrap())?;
            fs::write(&artifact, made)?;
            self.builds.set(self.builds.get() + 1);
            let built_at = SystemTime::UNIX_EPOCH + Duration::from_secs(self.builds.get());
            fs::File::options()
                .write(true)
                .open(artifact)?
                .set_modified(built_at)
        }
    }

    impl CommandRunner for FakeCargo {
        fn run(&self, spec: &CommandSpec) -> io::Result<()> {
            let wasm = ["src/shared.rs", "src/islands/counter.rs"];
            if spec.args.contains(&"wasm32-unknown-unknown".to_owned()) {
                return self.compile(&wasm, "target/app.wasm");
            }
            if spec.program == "cargo" {
                let route = self.read("src/route.rs");
                let island = self.read("src/islands/counter.rs");
                let need = island.split_once("needs ").map_or("", |(_, need)| need);
                if route.starts_with("broken") || !route.contains(need) {
                    return Err(io::Error::other("does not compile"));
                }
                return self.compile(&[wasm[0], wasm[1], "src/route.rs"], "target/app");
            }
            self.packaged.set(self.packaged.get() + 1);
            let flag = spec.args.iter().position(|arg| arg == "--out-dir");
            let pkg_dir = Path::new(&spec.args[flag.unwrap() + 1]);
            fs::copy(
                self.root.join("target/app.wasm"),
                pkg_dir.join("live_demo_bg.wasm"),
            )?;
            Ok(())
        }
    }

    impl FakeCargo {
        fn new() -> Self {
            let root = temp_dev_project();
            fs::create_dir_all(root.join("src/islands")).unwrap();
            fs::write(root.join("src/shared.rs"), "shared").unwrap();
            fs::write(root.join("src/islands/counter.rs"), "island").unwrap();
            fs::write(root.join("src/route.rs"), "route").unwrap();
            Self {
                root,
                builds: Cell::new(0),
                packaged: Cell::new(0),
            }
        }

        fn start(&self) -> DevSession<'_, FakeServer> {
            let mut session = DevSession::new(
                DevConfig::for_project(&self.root),
                self,
                FakeServer::default(),
            )
            .unwrap();
            session.plan.wasm = self.root.join("target/app.wasm");
            session.plan.server_binary = self.root.join("target/app");
            session.initial_start().unwrap();
            session
        }

        fn served_wasm(&self) -> String {
            fs::read_dir(self.root.join("dist/assets/_frosh"))
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .find(|path| path.extension().is_some_and(|ext| ext == "wasm"))
                .map(|path| fs::read_to_string(path).unwrap())
                .unwrap()
        }
    }

    // [spec:frosh:req:cli.smart-dev-watcher+3/test]
    #[test]
    fn edits_reach_every_crate_they_are_compiled_into() -> Result<(), String> {
        struct Step {
            edits: &'static [(&'static str, &'static str)],
            served_wasm: String,
            packaged: usize,
            restarts: usize,
        }

        const EDITS: [&[(&str, &str)]; 9] = [
            &[("src/islands/counter.rs", "island needs step")],
            &[("static/app.css", "a{}")],
            &[("src/route.rs", "route with step")],
            &[("src/route.rs", "route with step and max")],
            &[
                ("src/islands/counter.rs", "island needs max"),
                ("src/route.rs", "route with max"),
            ],
            &[("src/shared.rs", "shared changed")],
            &[("src/routes/mod.rs", "nothing compiles this")],
            &[("assets/styles.scss", "a { color: red; }")],
            &[("src/route.rs", "broken")],
        ];

        fn produce() -> Vec<Step> {
            let cargo = FakeCargo::new();
            let mut session = cargo.start();
            let steps = EDITS
                .into_iter()
                .map(|edits| {
                    let mut paths = Vec::new();
                    for (path, contents) in edits {
                        let path = cargo.root.join(path);
                        fs::create_dir_all(path.parent().unwrap()).unwrap();
                        fs::write(&path, contents).unwrap();
                        paths.push(path);
                    }
                    let _ = session.handle_changes(&paths);
                    Step {
                        edits,
                        served_wasm: cargo.served_wasm(),
                        packaged: cargo.packaged.get(),
                        restarts: session.server.starts - 1,
                    }
                })
                .collect();
            let _ = fs::remove_dir_all(&cargo.root);
            steps
        }

        fn assert_report(steps: Vec<Step>) -> Result<(), String> {
            let expected = [
                // Does not compile until the route passes the prop.
                ("shared+island", 1, 0),
                ("shared+island", 1, 0),
                ("shared+island needs step", 2, 1),
                ("shared+island needs step", 2, 2),
                ("shared+island needs max", 3, 3),
                ("shared changed+island needs max", 4, 4),
                ("shared changed+island needs max", 4, 4),
                ("shared changed+island needs max", 5, 5),
                ("shared changed+island needs max", 5, 5),
            ];
            for (step, expected) in steps.iter().zip(expected) {
                let found = (step.served_wasm.as_str(), step.packaged, step.restarts);
                if found != expected {
                    return Err(format!("{:?} gave {found:?}, not {expected:?}", step.edits));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:assets.dev-fingerprints/test]
    #[test]
    fn static_edits_change_the_page_version() -> Result<(), String> {
        type Edits = &'static [(&'static str, &'static str)];

        struct Step {
            edits: Edits,
            advanced: bool,
            starts: usize,
        }

        const STEPS: [(Edits, bool, usize); 6] = [
            (&[("static/app.css", "a{}")], true, 1),
            (&[("static/app.css", "")], false, 1),
            (
                &[("static/app.css", "b{}"), ("src/unused.rs", "x")],
                true,
                1,
            ),
            (
                &[("static/app.css", "c{}"), ("src/route.rs", "broken")],
                true,
                1,
            ),
            (&[("src/route.rs", "route fixed")], true, 2),
            // Written by the build of the step before.
            (&[("static/styles.css", "")], false, 2),
        ];

        fn produce() -> Vec<Step> {
            let cargo = FakeCargo::new();
            let mut session = cargo.start();
            let version = |session: &DevSession<'_, FakeServer>| {
                let server = session.server.running.as_ref().unwrap();
                fs::read_to_string(&server.env[PAGE_VERSION_FILE_ENV]).unwrap()
            };
            let mut previous = version(&session);
            let steps = STEPS
                .into_iter()
                .map(|(edits, ..)| {
                    for (path, contents) in edits.iter().filter(|(_, new)| !new.is_empty()) {
                        fs::write(cargo.root.join(path), contents).unwrap();
                    }
                    let paths: Vec<PathBuf> = edits.iter().map(|(path, _)| path.into()).collect();
                    let _ = session.handle_changes(&paths);
                    let current = version(&session);
                    let advanced = std::mem::replace(&mut previous, current.clone()) != current;
                    Step {
                        edits,
                        advanced,
                        starts: session.server.starts,
                    }
                })
                .collect();
            let _ = fs::remove_dir_all(&cargo.root);
            steps
        }

        fn assert_report(steps: Vec<Step>) -> Result<(), String> {
            for (step, (_, advanced, starts)) in steps.iter().zip(STEPS) {
                if (step.advanced, step.starts) != (advanced, starts) {
                    return Err(format!(
                        "after {:?} the version advanced: {}, servers started: {}",
                        step.edits, step.advanced, step.starts
                    ));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.stale-assets-warning/test]
    #[test]
    fn restarted_apps_find_their_assets_current() -> Result<(), String> {
        struct Report {
            packaged: usize,
            starts: usize,
            manifest: SystemTime,
            island: SystemTime,
        }

        fn produce() -> Report {
            let cargo = FakeCargo::new();
            let mut session = cargo.start();
            // Cargo has nothing to compile for a file that no module names.
            let island = cargo.root.join("src/islands/unused.rs");
            fs::write(&island, "").unwrap();
            session
                .handle_changes(std::slice::from_ref(&island))
                .unwrap();
            let route = cargo.root.join("src/route.rs");
            fs::write(&route, "route changed").unwrap();
            session.handle_changes(&[route]).unwrap();
            let edited_at = |path: PathBuf| fs::metadata(path).unwrap().modified().unwrap();
            let report = Report {
                packaged: cargo.packaged.get(),
                starts: session.server.starts,
                manifest: edited_at(cargo.root.join("dist/frosh-assets.json")),
                island: edited_at(island),
            };
            let _ = fs::remove_dir_all(&cargo.root);
            report
        }

        fn assert_report(
            Report {
                packaged,
                starts,
                manifest,
                island,
            }: Report,
        ) -> Result<(), String> {
            if (packaged, starts) != (1, 2) {
                return Err(format!("packaged {packaged} times, started {starts} times"));
            }
            if manifest < island {
                return Err("the app would call its current assets out of date".to_owned());
            }
            Ok(())
        }

        assert_report(produce())
    }

    #[test]
    fn dev_and_build_make_the_same_assets() -> Result<(), String> {
        struct Report {
            built: BuildManifest,
            developed: BuildManifest,
        }

        fn produce() -> Report {
            let cargo = FakeCargo::new();
            let config = BuildConfig {
                out_dir: cargo.root.join("built"),
                ..BuildConfig::for_project(&cargo.root)
            };
            let built = run_build(&config, &cargo).unwrap().manifest;
            cargo.start();
            let developed = fs::read(cargo.root.join("dist/frosh-assets.json")).unwrap();
            let _ = fs::remove_dir_all(&cargo.root);
            Report {
                built,
                developed: serde_json::from_slice(&developed).unwrap(),
            }
        }

        fn assert_report(Report { built, developed }: Report) -> Result<(), String> {
            if !built.entries.contains_key("/_frosh/live_demo_bg.wasm") || built != developed {
                return Err(format!("built {built:?}, but developed {developed:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.smart-dev-watcher+3/test]
    #[test]
    fn watches_find_edits_made_before_they_are_asked() -> Result<(), String> {
        struct Report {
            from_events: Option<Vec<PathBuf>>,
            from_polling: Option<Vec<PathBuf>>,
        }

        fn changes(polling: bool) -> Option<Vec<PathBuf>> {
            let root = temp_dev_project();
            let mut watch = ProjectWatch::start(&root, Duration::from_millis(20));
            if polling {
                watch.events = None;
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

    // [spec:frosh:req:cli.smart-dev-watcher+3/test]
    #[test]
    fn files_the_app_writes_are_no_edits() -> Result<(), String> {
        struct Report {
            in_repository: Vec<PathBuf>,
            elsewhere: Vec<PathBuf>,
        }

        fn changes(ignore_rules: Option<&str>) -> Vec<PathBuf> {
            let root = temp_dev_project();
            if let Some(rules) = ignore_rules {
                fs::write(root.join(".gitignore"), rules).unwrap();
                let git = Command::new("git").arg("init").current_dir(&root).output();
                assert!(git.unwrap().status.success());
            }
            let mut watch = ProjectWatch::start(&root, Duration::from_millis(20));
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

    // [spec:frosh:req:cli.smart-dev-watcher+3/test]
    #[test]
    fn invalid_routes_are_reported_until_they_are_fixed() -> Result<(), String> {
        struct Report {
            errors: [String; 2],
            after_fix: Result<DevReaction, String>,
            first_build: String,
        }

        fn produce() -> Report {
            let cargo = FakeCargo::new();
            let mut session = cargo.start();
            let routes = cargo.root.join("src/routes");
            let invalid = routes.join("[post-id].rs");
            fs::create_dir_all(&routes).unwrap();
            fs::write(&invalid, "pub async fn page() {}").unwrap();
            let mut edit = |path: &Path| {
                let reaction = session.handle_changes(&[path.to_path_buf()]);
                reaction.map_err(|err| err.to_string())
            };
            let route = cargo.root.join("src/route.rs");
            fs::write(&route, "route changed").unwrap();
            let errors = [edit(&invalid), edit(&route)].map(|outcome| outcome.unwrap_err());
            let first_build = run_dev_loop(DevConfig::for_project(&cargo.root), &cargo);
            fs::rename(&invalid, routes.join("[post_id].rs")).unwrap();
            let after_fix = edit(&invalid);
            let _ = fs::remove_dir_all(&cargo.root);
            Report {
                errors,
                after_fix,
                first_build: first_build.unwrap_err().to_string(),
            }
        }

        fn assert_report(
            Report {
                errors,
                after_fix,
                first_build,
            }: Report,
        ) -> Result<(), String> {
            for error in errors.iter().chain([&first_build]) {
                if !error.contains("post-id") {
                    return Err(format!("the route's error is {error:?}"));
                }
            }
            if after_fix != Ok(DevReaction::RestartedServer) {
                return Err(format!("the fixed route gave {after_fix:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
