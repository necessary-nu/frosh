use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use notify::{Event, RecursiveMode, Watcher};

use crate::build::{BuildConfig, CommandRunner, CommandSpec, detect_package_name};

pub const LIVE_RELOAD_CLIENT_JS: &str = r#"(() => {
  const es = new EventSource("/__frosh_reload");
  es.addEventListener("reload", () => location.reload());
})();"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ChangeKind {
    Ignored,
    Static,
    JsIslandOnly,
    IslandOnly,
    Server,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReloadEvent {
    StaticAsset,
    JsIslandBundle,
    IslandBundle,
    FullReload,
}

impl ReloadEvent {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::StaticAsset => "static",
            Self::JsIslandBundle => "js-island",
            Self::IslandBundle => "island",
            Self::FullReload => "full",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DevReaction {
    Noop,
    ReloadedStatic,
    RebuiltJsIslands,
    RebuiltIslands,
    RestartedServer,
}

pub trait ReloadBroadcaster {
    fn notify(&self, event: ReloadEvent);
}

pub trait ServerProcess {
    fn start(&mut self, binary: &Path, cwd: &Path) -> io::Result<()>;
    fn restart(&mut self, binary: &Path, cwd: &Path) -> io::Result<()>;
    fn stop(&mut self) -> io::Result<()>;
}

#[derive(Default)]
pub struct ChildServerProcess {
    child: Option<Child>,
}

impl ServerProcess for ChildServerProcess {
    fn start(&mut self, binary: &Path, cwd: &Path) -> io::Result<()> {
        let child = Command::new(binary).current_dir(cwd).spawn()?;
        self.child = Some(child);
        Ok(())
    }

    fn restart(&mut self, binary: &Path, cwd: &Path) -> io::Result<()> {
        self.stop()?;
        self.start(binary, cwd)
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

#[derive(Clone)]
pub struct SseReloadBroadcaster {
    clients: Arc<Mutex<Vec<TcpStream>>>,
    local_port: u16,
}

impl SseReloadBroadcaster {
    pub fn bind(port: u16) -> io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", port))?;
        let local_port = listener.local_addr()?.port();
        let clients: Arc<Mutex<Vec<TcpStream>>> = Arc::new(Mutex::new(Vec::new()));
        let accept_clients = Arc::clone(&clients);
        thread::spawn(move || {
            for incoming in listener.incoming().flatten() {
                let mut stream = incoming;
                let header = "HTTP/1.1 200 OK\r\n\
                              Content-Type: text/event-stream\r\n\
                              Cache-Control: no-cache\r\n\
                              Connection: keep-alive\r\n\r\n";
                if stream.write_all(header.as_bytes()).is_ok()
                    && stream.flush().is_ok()
                    && let Ok(mut list) = accept_clients.lock()
                {
                    list.push(stream);
                }
            }
        });
        Ok(Self {
            clients,
            local_port,
        })
    }

    pub fn port(&self) -> u16 {
        self.local_port
    }
}

impl ReloadBroadcaster for SseReloadBroadcaster {
    fn notify(&self, event: ReloadEvent) {
        let payload = format!("event: reload\ndata: {}\n\n", event.as_str());
        if let Ok(mut list) = self.clients.lock() {
            list.retain_mut(|stream| {
                stream.write_all(payload.as_bytes()).is_ok() && stream.flush().is_ok()
            });
        }
    }
}

fn is_ignored_component(name: &str) -> bool {
    matches!(name, "target" | "dist" | ".git" | "node_modules")
        || name.ends_with(".swp")
        || name.ends_with('~')
        || name == ".DS_Store"
}

// [spec:frosh:req:cli.smart-dev-watcher+1]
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
        return ChangeKind::Ignored;
    }
    if parts[0] == "static" || parts[0] == "public" {
        return ChangeKind::Static;
    }
    let is_js_ext = matches!(
        path.extension().and_then(|e| e.to_str()),
        Some("js" | "mjs" | "ts" | "tsx" | "jsx")
    );
    if parts[0] == "js_islands"
        || (is_js_ext
            && (parts[0] == "islands"
                || (parts.len() >= 2 && parts[0] == "src" && parts[1] == "islands")))
    {
        return ChangeKind::JsIslandOnly;
    }
    if parts[0] == "islands"
        || (parts.len() >= 2 && parts[0] == "src" && parts[1] == "islands")
        || parts.contains(&"_islands")
    {
        return ChangeKind::IslandOnly;
    }
    ChangeKind::Server
}

// [spec:frosh:req:cli.smart-dev-watcher+1]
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
    pub fn capture(root: &Path) -> io::Result<Self> {
        let mut files = BTreeMap::new();
        scan_snapshot(root, root, &mut files)?;
        Ok(Self { files })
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

fn scan_snapshot(
    root: &Path,
    current: &Path,
    out: &mut BTreeMap<PathBuf, (u64, SystemTime)>,
) -> io::Result<()> {
    if !current.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(current)?.flatten() {
        let path = entry.path();
        if let Some(name) = path.file_name().and_then(|n| n.to_str())
            && is_ignored_component(name)
        {
            continue;
        }
        if path.is_dir() {
            scan_snapshot(root, &path, out)?;
        } else if let Ok(meta) = entry.metadata()
            && meta.is_file()
        {
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            let rel = path.strip_prefix(root).unwrap_or(&path).to_path_buf();
            out.insert(rel, (meta.len(), modified));
        }
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub struct DevConfig {
    pub project_dir: PathBuf,
    pub out_dir: PathBuf,
    pub package_name: Option<String>,
    pub reload_port: u16,
    pub poll_interval: Duration,
}

impl DevConfig {
    pub fn for_project(project_dir: impl Into<PathBuf>) -> Self {
        let root = project_dir.into();
        Self {
            out_dir: root.join("dist"),
            project_dir: root,
            package_name: None,
            reload_port: 35729,
            poll_interval: Duration::from_millis(200),
        }
    }
}

pub struct DevSession<'a, P: ServerProcess, B: ReloadBroadcaster> {
    config: DevConfig,
    package_name: String,
    runner: &'a dyn CommandRunner,
    server: P,
    broadcaster: B,
}

impl<'a, P: ServerProcess, B: ReloadBroadcaster> DevSession<'a, P, B> {
    pub fn new(
        config: DevConfig,
        runner: &'a dyn CommandRunner,
        server: P,
        broadcaster: B,
    ) -> io::Result<Self> {
        let package_name = match &config.package_name {
            Some(name) => name.clone(),
            None => detect_package_name(&config.project_dir)?,
        };
        Ok(Self {
            config,
            package_name,
            runner,
            server,
            broadcaster,
        })
    }

    pub fn into_parts(self) -> (P, B) {
        (self.server, self.broadcaster)
    }

    fn server_binary(&self) -> PathBuf {
        crate::build::resolve_target_dir(&self.config.project_dir)
            .join("debug")
            .join(&self.package_name)
    }

    fn native_build_command(&self) -> CommandSpec {
        // The same value as `run_build` sets: Cargo rebuilds the app whenever
        // it changes.
        let mut env = BTreeMap::new();
        env.insert("FROSH_CLI".to_owned(), "build".to_owned());
        CommandSpec {
            program: "cargo".to_owned(),
            args: vec!["build".to_owned()],
            cwd: self.config.project_dir.clone(),
            env,
        }
    }

    fn build_all(&self) -> io::Result<()> {
        let mut build_cfg = BuildConfig::for_project(&self.config.project_dir);
        build_cfg.out_dir = self.config.out_dir.clone();
        build_cfg.package_name = Some(self.package_name.clone());
        crate::build::run_build(&build_cfg, self.runner)?;
        Ok(())
    }

    pub fn initial_start(&mut self) -> io::Result<()> {
        self.build_all()?;
        let bin = self.server_binary();
        self.server.start(&bin, &self.config.project_dir)
    }

    fn rebuild_islands(&mut self) -> io::Result<()> {
        // First, so that an island that does not compile for the server stops
        // here, before the assets the running server uses are replaced.
        self.runner.run(&self.native_build_command())?;
        self.build_all()?;
        let bin = self.server_binary();
        self.server.restart(&bin, &self.config.project_dir)
    }

    // [spec:frosh:req:cli.smart-dev-watcher+1]
    pub fn handle_changes(&mut self, changed_paths: &[PathBuf]) -> io::Result<DevReaction> {
        match classify_batch(&self.config.project_dir, changed_paths) {
            ChangeKind::Ignored => Ok(DevReaction::Noop),
            ChangeKind::Static => {
                self.broadcaster.notify(ReloadEvent::StaticAsset);
                Ok(DevReaction::ReloadedStatic)
            }
            ChangeKind::JsIslandOnly => {
                self.rebuild_islands()?;
                self.broadcaster.notify(ReloadEvent::JsIslandBundle);
                Ok(DevReaction::RebuiltJsIslands)
            }
            ChangeKind::IslandOnly => {
                self.rebuild_islands()?;
                self.broadcaster.notify(ReloadEvent::IslandBundle);
                Ok(DevReaction::RebuiltIslands)
            }
            ChangeKind::Server => {
                crate::build::sync_generated_routes_module(&self.config.project_dir)?;
                self.runner.run(&self.native_build_command())?;
                let bin = self.server_binary();
                self.server.restart(&bin, &self.config.project_dir)?;
                self.broadcaster.notify(ReloadEvent::FullReload);
                Ok(DevReaction::RestartedServer)
            }
        }
    }
}

fn collect_event_paths(watch_root: &Path, event: Event, out: &mut BTreeSet<PathBuf>) {
    for path in event.paths {
        if classify_path(watch_root, &path) != ChangeKind::Ignored {
            let rel = path.strip_prefix(watch_root).unwrap_or(&path).to_path_buf();
            out.insert(rel);
        }
    }
}

fn collect_debounced_changes(
    watch_root: &Path,
    rx: &mpsc::Receiver<notify::Result<Event>>,
    debounce: Duration,
) -> Option<Vec<PathBuf>> {
    let mut changed = BTreeSet::new();
    while changed.is_empty() {
        let Ok(res) = rx.recv() else {
            return None;
        };
        if let Ok(event) = res {
            collect_event_paths(watch_root, event, &mut changed);
        }
    }

    let deadline = Instant::now() + debounce;
    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        match rx.recv_timeout(remaining) {
            Ok(Ok(event)) => collect_event_paths(watch_root, event, &mut changed),
            Ok(Err(_)) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => break,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    Some(changed.into_iter().collect())
}

fn run_polling_loop<P: ServerProcess, B: ReloadBroadcaster>(
    session: &mut DevSession<'_, P, B>,
    project_dir: &Path,
    poll_interval: Duration,
) -> io::Result<()> {
    let mut prev = DirSnapshot::capture(project_dir)?;
    loop {
        thread::sleep(poll_interval);
        let next = DirSnapshot::capture(project_dir)?;
        let changed = prev.diff(&next);
        if !changed.is_empty() {
            let _ = session.handle_changes(&changed);
            prev = DirSnapshot::capture(project_dir)?;
        } else {
            prev = next;
        }
    }
}

pub fn run_dev_loop(config: DevConfig, runner: &dyn CommandRunner) -> io::Result<()> {
    let broadcaster = SseReloadBroadcaster::bind(config.reload_port)?;
    let poll_interval = config.poll_interval;
    let project_dir = config.project_dir.clone();
    let mut session = DevSession::new(config, runner, ChildServerProcess::default(), broadcaster)?;
    session.initial_start()?;

    let watch_root = fs::canonicalize(&project_dir).unwrap_or_else(|_| project_dir.clone());
    let (tx, rx) = mpsc::channel::<notify::Result<Event>>();
    let watcher_setup = notify::recommended_watcher(tx).and_then(|mut watcher| {
        watcher.watch(&watch_root, RecursiveMode::Recursive)?;
        Ok(watcher)
    });

    match watcher_setup {
        Ok(_watcher) => {
            while let Some(changed) = collect_debounced_changes(&watch_root, &rx, poll_interval) {
                let _ = session.handle_changes(&changed);
            }
            Ok(())
        }
        Err(_) => run_polling_loop(&mut session, &project_dir, poll_interval),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    use notify::{Event, EventKind};

    use super::{
        ChangeKind, DevConfig, DevReaction, DevSession, DirSnapshot, ReloadBroadcaster,
        ReloadEvent, ServerProcess, classify_batch, classify_path, collect_debounced_changes,
    };
    use crate::build::{CommandRunner, CommandSpec};

    static DEV_TMP_SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_dev_project() -> PathBuf {
        let id = DEV_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("frosh_dev_test_{}_{}", std::process::id(), id));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("static")).unwrap();
        fs::create_dir_all(root.join("islands")).unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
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
        binary: Option<PathBuf>,
        starts: usize,
        restarts: usize,
        stops: usize,
    }

    impl ServerProcess for FakeServer {
        fn start(&mut self, binary: &Path, _cwd: &Path) -> io::Result<()> {
            self.binary = Some(binary.to_path_buf());
            self.starts += 1;
            Ok(())
        }
        fn restart(&mut self, binary: &Path, _cwd: &Path) -> io::Result<()> {
            self.binary = Some(binary.to_path_buf());
            self.restarts += 1;
            Ok(())
        }
        fn stop(&mut self) -> io::Result<()> {
            self.stops += 1;
            Ok(())
        }
    }

    #[derive(Default)]
    struct RecordingBroadcaster {
        events: RefCell<Vec<ReloadEvent>>,
    }

    impl ReloadBroadcaster for RecordingBroadcaster {
        fn notify(&self, event: ReloadEvent) {
            self.events.borrow_mut().push(event);
        }
    }

    // [spec:frosh:req:cli.smart-dev-watcher+1/test]
    #[test]
    fn dev_watcher_classifies_changes_and_minimizes_rebuilds() {
        let root = temp_dev_project();
        assert_eq!(
            classify_path(&root, &root.join("static/app.css")),
            ChangeKind::Static
        );
        assert_eq!(
            classify_path(&root, &root.join("islands/counter.rs")),
            ChangeKind::IslandOnly
        );
        assert_eq!(
            classify_path(&root, &root.join("src/routes/blog/_islands/like.rs")),
            ChangeKind::IslandOnly
        );
        assert_eq!(
            classify_path(&root, &root.join("src/routes/index.rs")),
            ChangeKind::Server
        );
        assert_eq!(
            classify_path(&root, &root.join("target/debug/app")),
            ChangeKind::Ignored
        );
        assert_eq!(
            classify_batch(
                &root,
                &[root.join("static/a.css"), root.join("islands/counter.rs")]
            ),
            ChangeKind::IslandOnly
        );

        let snap1 = DirSnapshot::capture(&root).unwrap();
        fs::write(root.join("static/new.css"), "h1{color:red}").unwrap();
        let snap2 = DirSnapshot::capture(&root).unwrap();
        assert_eq!(snap1.diff(&snap2), vec![PathBuf::from("static/new.css")]);

        let runner = RecordingRunner::default();
        let cfg = DevConfig::for_project(&root);
        let mut session = DevSession::new(
            cfg,
            &runner,
            FakeServer::default(),
            RecordingBroadcaster::default(),
        )
        .unwrap();

        let r_static = session
            .handle_changes(&[root.join("static/app.css")])
            .unwrap();
        assert_eq!(r_static, DevReaction::ReloadedStatic);
        assert!(runner.cmds.borrow().is_empty());

        let r_island = session
            .handle_changes(&[root.join("islands/counter.rs")])
            .unwrap();
        assert_eq!(r_island, DevReaction::RebuiltIslands);
        assert_eq!(runner.cmds.borrow().len(), 4);
        assert!(
            runner.cmds.borrow()[1]
                .args
                .contains(&"wasm32-unknown-unknown".to_owned())
        );
        assert_eq!(runner.cmds.borrow()[2].program, "wasm-bindgen");

        let r_server = session.handle_changes(&[root.join("src/main.rs")]).unwrap();
        assert_eq!(r_server, DevReaction::RestartedServer);
        assert_eq!(runner.cmds.borrow().len(), 5);
        assert_eq!(runner.cmds.borrow()[4].args, vec!["build"]);

        let (server, broadcaster) = session.into_parts();
        assert_eq!(server.restarts, 2);
        assert_eq!(
            *broadcaster.events.borrow(),
            vec![
                ReloadEvent::StaticAsset,
                ReloadEvent::IslandBundle,
                ReloadEvent::FullReload,
            ]
        );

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
                RecordingBroadcaster::default(),
            )
            .unwrap();
            session.initial_start().unwrap();
            session
                .handle_changes(&[PathBuf::from("islands/counter.rs")])
                .unwrap();
            let binary = session.into_parts().0.binary;
            let commands = runner.cmds.into_inner();
            let bindgen = commands.iter().rfind(|cmd| cmd.program == "wasm-bindgen");
            let target = fs::canonicalize(&root).unwrap().join("target");
            let _ = fs::remove_dir_all(&root);
            Report {
                target,
                binary,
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

    // [spec:frosh:req:cli.smart-dev-watcher+1/test]
    #[test]
    fn island_edits_reach_the_served_assets() -> Result<(), String> {
        struct Report {
            served: Vec<String>,
            restarts: usize,
            served_after_error: Vec<String>,
            restarts_after_error: usize,
        }

        /// Stands in for Cargo and wasm-bindgen: bundles the island's source.
        struct SourceBundler {
            root: PathBuf,
        }

        impl CommandRunner for SourceBundler {
            fn run(&self, spec: &CommandSpec) -> io::Result<()> {
                let source = fs::read(self.root.join("islands/counter.rs"))?;
                if source.starts_with(b"broken") && spec.program == "cargo" {
                    return Err(io::Error::other("does not compile"));
                }
                if spec.program == "wasm-bindgen"
                    && let Some(flag) = spec.args.iter().position(|arg| arg == "--out-dir")
                {
                    let pkg_dir = Path::new(&spec.args[flag + 1]);
                    fs::write(pkg_dir.join("live_demo_bg.wasm"), source)?;
                }
                Ok(())
            }
        }

        fn served_wasm(root: &Path) -> Vec<String> {
            fs::read_dir(root.join("dist/assets/_frosh"))
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "wasm"))
                .map(|path| fs::read_to_string(path).unwrap())
                .collect()
        }

        fn produce() -> Report {
            let root = temp_dev_project();
            let island = root.join("islands/counter.rs");
            fs::write(&island, "first").unwrap();
            let runner = SourceBundler { root: root.clone() };
            let mut session = DevSession::new(
                DevConfig::for_project(&root),
                &runner,
                FakeServer::default(),
                RecordingBroadcaster::default(),
            )
            .unwrap();
            session.initial_start().unwrap();
            fs::write(&island, "second").unwrap();
            session
                .handle_changes(std::slice::from_ref(&island))
                .unwrap();
            let served = served_wasm(&root);
            let restarts = session.server.restarts;
            fs::write(&island, "broken").unwrap();
            let failed = session.handle_changes(std::slice::from_ref(&island));
            assert!(failed.is_err());
            let served_after_error = served_wasm(&root);
            let restarts_after_error = session.server.restarts;
            let _ = fs::remove_dir_all(&root);
            Report {
                served,
                restarts,
                served_after_error,
                restarts_after_error,
            }
        }

        fn assert_report(
            Report {
                served,
                restarts,
                served_after_error,
                restarts_after_error,
            }: Report,
        ) -> Result<(), String> {
            if served != ["second"] || restarts != 1 {
                return Err(format!("served {served:?} after {restarts} restarts"));
            }
            if served_after_error != ["second"] || restarts_after_error != 1 {
                return Err(format!(
                    "a compile error disturbed the running app: {served_after_error:?}"
                ));
            }
            Ok(())
        }

        assert_report(produce())
    }

    #[test]
    fn debounced_watcher_filters_ignored_and_coalesces_bursts() {
        let root = temp_dev_project();
        let (tx, rx) = mpsc::channel();

        let ignored = Event::new(EventKind::Any).add_path(root.join("target/debug/live-demo"));
        let css = Event::new(EventKind::Any).add_path(root.join("static/app.css"));
        let island_a = Event::new(EventKind::Any).add_path(root.join("islands/counter.rs"));
        let island_dup = Event::new(EventKind::Any).add_path(root.join("islands/counter.rs"));
        tx.send(Ok(ignored)).unwrap();
        tx.send(Ok(css)).unwrap();
        tx.send(Ok(island_a)).unwrap();
        tx.send(Ok(island_dup)).unwrap();
        drop(tx);

        let batch = collect_debounced_changes(&root, &rx, Duration::from_millis(20)).unwrap();
        assert_eq!(
            batch,
            vec![
                PathBuf::from("islands/counter.rs"),
                PathBuf::from("static/app.css"),
            ]
        );
        assert!(collect_debounced_changes(&root, &rx, Duration::from_millis(20)).is_none());

        let _ = fs::remove_dir_all(&root);
    }
}
