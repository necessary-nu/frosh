use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use frosh_build::files_written_by;
use frosh_server::PAGE_VERSION_FILE_ENV;
use serde::Deserialize;

use crate::build::{
    BuildConfig, BuildPlan, CommandRunner, CommandSpec, check_out_dir, confirm_client,
    plan_build_commands, scripts_of, sources_of, stage_client, sync_generated_routes_module,
};
use crate::js_inputs::config_files;
use crate::metadata::Package;
use crate::runner::start_error;
use crate::watch::{ChangeKind, Snapshot, SourceWatch, classify, is_byproduct};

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
    #[cfg(windows)]
    job: Option<crate::job::Job>,
}

impl ServerProcess for ChildServerProcess {
    fn start(&mut self, spec: &CommandSpec) -> io::Result<()> {
        let child = Command::new(&spec.program)
            .args(&spec.args)
            .current_dir(&spec.cwd)
            .envs(&spec.env)
            .spawn()
            .map_err(|err| start_error(&spec.program, &spec.cwd, err))?;
        #[cfg(windows)]
        match crate::job::Job::holding(&child) {
            Ok(job) => self.job = Some(job),
            Err(err) => eprintln!("warning: the server may outlive frosh dev: {err}"),
        }
        self.child = Some(child);
        Ok(())
    }

    fn stop(&mut self) -> io::Result<()> {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        // Ends what the server has started, too.
        #[cfg(windows)]
        drop(self.job.take());
        Ok(())
    }
}

impl Drop for ChildServerProcess {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

#[derive(Clone, Debug)]
pub struct DevConfig {
    pub project_dir: PathBuf,
    pub out_dir: PathBuf,
    pub poll_interval: Duration,
}

impl DevConfig {
    pub fn for_project(project_dir: impl Into<PathBuf>) -> Self {
        let root = project_dir.into();
        Self {
            out_dir: root.join("dist"),
            project_dir: root,
            poll_interval: Duration::from_millis(200),
        }
    }
}

/// The pages that browsers have open.
struct OpenPages {
    project_dir: PathBuf,
    /// Tells the running server when they have gone out of date.
    version_file: PathBuf,
    /// The static files that pages of the current version show. A build script
    /// may write some, which are no news once the server has restarted. `None`
    /// before the first server has started.
    shown: Option<[Snapshot; 2]>,
    /// Static files that have changed when no build script ran. People edit these,
    /// so they do it as well when one runs.
    edited: BTreeSet<PathBuf>,
}

const STATIC_DIRS: [&str; 2] = ["static", "public"];

impl OpenPages {
    fn static_files(&self) -> [Snapshot; 2] {
        STATIC_DIRS.map(|dir| {
            let is_kept = |file: &Path| !is_byproduct(&Path::new(dir).join(file));
            Snapshot::below(&self.project_dir.join(dir), is_kept)
        })
    }

    // [spec:frosh:req:assets.dev-fingerprints]
    fn show(&mut self, static_files: [Snapshot; 2]) -> io::Result<()> {
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
        let version = now.map_err(io::Error::other)?.as_nanos().to_string();
        // The server may read it at any moment, and must not find half of it.
        let written = self.version_file.with_extension("new");
        fs::write(&written, version)?;
        fs::rename(written, &self.version_file)?;
        self.shown = Some(static_files);
        Ok(())
    }

    /// Runs `build`, during which the server can still show edits to static files.
    /// Those that `is_built` says the build itself makes have to wait.
    fn while_building<T>(
        &mut self,
        interval: Duration,
        is_built: impl Fn(&Path) -> bool + Send,
        build: impl FnOnce() -> io::Result<T>,
    ) -> io::Result<T> {
        let (is_running, is_over) = mpsc::channel();
        thread::scope(move |scope| {
            scope.spawn(move || self.follow_static_edits(interval, is_built, &is_over));
            let _is_running: mpsc::Sender<()> = is_running;
            build()
        })
    }

    /// Shows them until `is_over` hangs up.
    // [spec:frosh:req:cli.smart-dev-watcher+12]
    fn follow_static_edits(
        &mut self,
        interval: Duration,
        is_built: impl Fn(&Path) -> bool,
        is_over: &Receiver<()>,
    ) {
        let mut pause = interval;
        let mut previous = None;
        while is_over.recv_timeout(pause) == Err(RecvTimeoutError::Timeout) {
            let began = Instant::now();
            let found = self.static_files();
            // Many files take long to look at, and the build needs the disk.
            pause = interval.max(began.elapsed() * 10);
            let Some(shown) = &self.shown else {
                return;
            };
            let changed = (0..STATIC_DIRS.len()).flat_map(|index| {
                let dir = self.project_dir.join(STATIC_DIRS[index]);
                let files = shown[index].differences(&found[index]).into_iter();
                files.map(move |file| dir.join(file))
            });
            let is_edited = |file: &PathBuf| self.edited.contains(file) || !is_built(file);
            let edited: Vec<PathBuf> = changed.filter(is_edited).collect();
            // An editor saves several files one after another.
            let is_settled = previous.as_ref() == Some(&found);
            previous = Some(found.clone());
            if !edited.is_empty() && is_settled {
                self.edited.extend(edited);
                // What fails here is tried again, and reported, after the build.
                let _ = self.show(found);
            }
        }
    }
}

/// Tells what the app's build script writes from what is edited.
struct ScriptRuns<'a> {
    package_id: Option<&'a str>,
    /// The static files that it can write, if its text tells.
    writes: Option<BTreeSet<PathBuf>>,
    seen: Mutex<SeenRuns>,
}

#[derive(Default)]
struct SeenRuns {
    /// From when to when it ran, once for each time Cargo compiled.
    over: Vec<(SystemTime, SystemTime)>,
    may_run_now: bool,
}

impl SeenRuns {
    fn may_have_written(&self, file: &Path) -> bool {
        let written = modified_at(file);
        let is_during = |&(started, ended): &(SystemTime, SystemTime)| {
            written.is_some_and(|written| (started..=ended).contains(&written))
        };
        self.may_run_now || self.over.iter().any(is_during)
    }
}

/// What Cargo says when the script is done, or did not have to run again.
#[derive(Deserialize)]
struct ScriptMessage {
    reason: String,
    package_id: String,
    out_dir: PathBuf,
}

impl ScriptMessage {
    /// Cargo writes a file when it starts a script. It is not documented, and its
    /// place depends on the version.
    fn started_at(&self) -> Option<SystemTime> {
        let places = ["../invoked.timestamp", "../run/invoked.timestamp"];
        let mut found = places.iter().map(|place| self.out_dir.join(place));
        found.find_map(|file| modified_at(&file))
    }
}

impl ScriptRuns<'_> {
    fn seen(&self) -> MutexGuard<'_, SeenRuns> {
        self.seen.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn may_have_written(&self, file: &Path) -> bool {
        let writes = self.writes.as_ref();
        writes.is_none_or(|files| files.contains(file)) && self.seen().may_have_written(file)
    }

    /// `started` is `None` if that is not known, but not before `earliest`.
    fn note_end(&self, earliest: SystemTime, started: Option<SystemTime>) {
        let mut seen = self.seen();
        seen.may_run_now = false;
        let started = started.unwrap_or(earliest);
        if started >= earliest {
            seen.over.push((started, SystemTime::now()));
        }
    }

    fn compile(&self, runner: &dyn CommandRunner, spec: &CommandSpec) -> io::Result<()> {
        let began = SystemTime::now();
        self.seen().may_run_now = true;
        let compiled = runner.run_reading(spec, &mut |line| {
            if let Ok(message) = serde_json::from_str::<ScriptMessage>(line)
                && message.reason == "build-script-executed"
                && Some(message.package_id.as_str()) == self.package_id
            {
                self.note_end(began, message.started_at());
            }
        });
        if self.seen().may_run_now {
            self.note_end(began, None);
        }
        compiled
    }
}

pub struct DevSession<'a, P: ServerProcess> {
    build: BuildConfig,
    plan: BuildPlan,
    server_binary: PathBuf,
    runner: &'a dyn CommandRunner,
    server: P,
    pages: OpenPages,
    /// Those of the last build.
    script_runs: SeenRuns,
    poll_interval: Duration,
    /// When Cargo made the running binary, and the WASM the client assets were
    /// built from. `None` is out of date whatever Cargo says.
    running_server: Option<SystemTime>,
    packaged_wasm: Option<SystemTime>,
    /// What the JavaScript islands were built from.
    scripts: BTreeSet<PathBuf>,
}

impl<'a, P: ServerProcess> DevSession<'a, P> {
    pub fn new(config: DevConfig, runner: &'a dyn CommandRunner, server: P) -> io::Result<Self> {
        let build = BuildConfig {
            out_dir: config.out_dir,
            ..BuildConfig::for_project(config.project_dir)
        }
        .absolute()?;
        check_out_dir(&build)?;
        let mut plan = plan_build_commands(&build, None)?;
        let server_binary = plan.server_binary.clone().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "the app in {} has no binary to run. Add src/main.rs, which starts the server",
                    build.project_dir.display()
                ),
            )
        })?;
        // Messages for `ScriptRuns`. People get to see what they always do.
        for command in [&mut plan.compile_server, &mut plan.compile_wasm] {
            let format = "--message-format=json-render-diagnostics";
            command.args.push(format.to_owned());
        }
        Ok(Self {
            pages: OpenPages {
                project_dir: build.project_dir.clone(),
                version_file: build.out_dir.join("page-version"),
                shown: None,
                edited: BTreeSet::new(),
            },
            script_runs: SeenRuns::default(),
            poll_interval: config.poll_interval,
            build,
            plan,
            server_binary,
            runner,
            server,
            running_server: None,
            packaged_wasm: None,
            scripts: BTreeSet::new(),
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
        self.pages.show(self.pages.static_files())?;
        self.server.start(&CommandSpec {
            program: self.server_binary.to_string_lossy().into_owned(),
            args: Vec::new(),
            cwd: self.build.project_dir.clone(),
            env: BTreeMap::from([(
                PAGE_VERSION_FILE_ENV.to_owned(),
                self.pages.version_file.to_string_lossy().into_owned(),
            )]),
        })?;
        self.running_server = modified_at(&self.server_binary);
        Ok(())
    }

    /// Builds what is out of date. Cargo is asked rather than the edited paths,
    /// since an island may use any module of the app.
    fn rebuild(&mut self) -> io::Result<DevReaction> {
        let (build, plan, runner) = (&self.build, &self.plan, self.runner);
        let package = plan.workspace.package_in(&build.project_dir);
        let script = ScriptRuns {
            package_id: package.map(|package| package.id.as_str()),
            writes: match package.map(Package::build_script) {
                Some(Some(script)) => files_written_by(&build.project_dir, script),
                Some(None) => Some(BTreeSet::new()),
                None => None,
            },
            seen: Mutex::default(),
        };
        let is_built = |file: &Path| script.may_have_written(file);
        let (scripts, packaged_wasm) = (&self.scripts, self.packaged_wasm);
        sync_generated_routes_module(&build.project_dir)?;
        let built = self.pages.while_building(self.poll_interval, is_built, || {
            script.compile(runner, &plan.compile_server)?;
            script.compile(runner, &plan.compile_wasm)?;
            let wasm = modified_at(&plan.wasm);
            let is_packaged = wasm.is_some() && wasm == packaged_wasm;
            // The second fails when the output directory has been deleted.
            if is_packaged && confirm_client(build, plan, scripts).is_ok() {
                return Ok(None);
            }
            Ok(Some((wasm, stage_client(build, plan, runner))))
        });
        let runs = script.seen.into_inner();
        self.script_runs = runs.unwrap_or_else(|e| e.into_inner());
        if let Some((wasm, staged)) = built? {
            let client = match staged {
                Ok(client) => client,
                Err(err) => {
                    // The next edit may be to a script that broke this build.
                    self.scripts.extend(scripts_of(&self.build)?);
                    return Err(err);
                }
            };
            // The server that is running has no assets from here on.
            client.publish(&self.build)?;
            self.scripts = client.scripts;
            self.packaged_wasm = wasm;
            return Ok(DevReaction::RebuiltClient);
        }
        let server = modified_at(&self.server_binary);
        if server.is_some() && server == self.running_server {
            return Ok(DevReaction::Noop);
        }
        Ok(DevReaction::RestartedServer)
    }

    /// What the last builds read from anywhere, except for packages of a
    /// registry or a repository.
    // [spec:frosh:req:cli.smart-dev-watcher+12]
    fn outside_sources(&self) -> BTreeSet<PathBuf> {
        let artifacts = [&self.server_binary, &self.plan.wasm];
        let compiled = artifacts.map(|artifact| sources_of(artifact).unwrap_or_default());
        let mut sources: BTreeSet<PathBuf> = compiled.into_iter().flatten().collect();
        // Cargo does not list the manifests it read.
        let manifests: BTreeSet<PathBuf> = sources
            .iter()
            .filter_map(|source| {
                let mut manifests = source.ancestors().map(|dir| dir.join("Cargo.toml"));
                manifests.find(|manifest| manifest.is_file())
            })
            .collect();
        sources.extend(manifests);
        let workspace = &self.plan.workspace.root;
        sources.extend(["Cargo.toml", "Cargo.lock"].map(|name| workspace.join(name)));
        let scripts = frosh_build::js_island_sources(&self.build.project_dir);
        sources.extend(scripts.unwrap_or_default());
        sources.extend(self.scripts.iter().cloned());
        sources.extend(config_files(&self.scripts));
        sources
    }

    // [spec:frosh:req:cli.smart-dev-watcher+12]
    pub fn handle_changes(&mut self, changed_paths: &[PathBuf]) -> io::Result<DevReaction> {
        let project_dir = &self.build.project_dir;
        let kind_of = |path: &PathBuf| classify(path.strip_prefix(project_dir).unwrap_or(path));
        let kinds = changed_paths.iter().map(kind_of);
        let is_static = |path: &&PathBuf| kind_of(path) == ChangeKind::Static;
        let changed = changed_paths.iter().filter(is_static);
        let changed = changed.map(|path| project_dir.join(path));
        let edited = changed.filter(|file| !self.script_runs.may_have_written(file));
        self.pages.edited.extend(edited);
        let rebuilt = match kinds.max() {
            None | Some(ChangeKind::Static) => Ok(DevReaction::Noop),
            Some(ChangeKind::Cargo) => self.rebuild(),
            Some(ChangeKind::Other) => {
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
        let static_files = self.pages.static_files();
        if self.pages.shown.as_ref() == Some(&static_files) {
            return rebuilt;
        }
        self.pages.show(static_files)?;
        rebuilt.map(|_| DevReaction::ReloadedStatic)
    }
}

fn modified_at(file: &Path) -> Option<SystemTime> {
    fs::metadata(file).and_then(|meta| meta.modified()).ok()
}

pub fn run_dev_loop(config: DevConfig, runner: &dyn CommandRunner) -> io::Result<()> {
    let interval = config.poll_interval;
    let mut session = DevSession::new(config, runner, ChildServerProcess::default())?;
    let outputs = [
        session.plan.workspace.target_dir.as_path(),
        &session.build.out_dir,
    ];
    // Before the build, which takes long enough to make edits in.
    let mut watch = SourceWatch::start(&session.build.project_dir, &outputs, interval)?;
    let mut build_began = SystemTime::now();
    session.initial_start()?;
    loop {
        watch.follow(session.outside_sources(), build_began);
        let changed = watch.next_changes();
        build_began = SystemTime::now();
        if let Err(err) = session.handle_changes(&changed) {
            eprintln!("error: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeSet;
    use std::env::consts::EXE_SUFFIX;
    use std::fs;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;
    use std::time::{Duration, Instant, SystemTime};

    use frosh_server::PAGE_VERSION_FILE_ENV;
    use serde_json::json;

    use super::{
        ChildServerProcess, DevConfig, DevReaction, DevSession, ServerProcess, run_dev_loop,
    };
    use crate::build::{BuildConfig, BuildManifest, CommandRunner, CommandSpec, run_build};
    use crate::client_sources::ClientSources;
    use crate::metadata::{Workspace, cargo_metadata, read_metadata};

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
        fs::write(root.join("src/main.rs"), "fn main() {}").unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"live-demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
             [lib]\ncrate-type = [\"cdylib\", \"rlib\"]\n",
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

    // [spec:frosh:req:cli.smart-dev-watcher+12/test]
    #[test]
    fn sessions_run_only_the_steps_an_edit_needs() -> Result<(), String> {
        struct Report {
            after_static_edit: Vec<String>,
            after_other_edit: Vec<String>,
        }

        fn produce() -> Report {
            let root = temp_dev_project();
            let runner = RecordingRunner::default();
            let config = DevConfig::for_project(&root);
            let mut session = DevSession::new(config, &runner, FakeServer::default()).unwrap();
            session.initial_start().unwrap();
            let mut steps_after = |edited: &str| {
                runner.cmds.borrow_mut().clear();
                fs::create_dir_all(root.join(edited).parent().unwrap()).unwrap();
                fs::write(root.join(edited), "a { color: red; }").unwrap();
                session.handle_changes(&[root.join(edited)]).unwrap();
                let commands = runner.cmds.borrow();
                let steps = commands.iter().map(|spec| {
                    let is_wasm = spec.args.iter().any(|arg| arg.starts_with("wasm32"));
                    format!("{}{}", spec.program, if is_wasm { " wasm" } else { "" })
                });
                steps.collect()
            };
            let report = Report {
                after_static_edit: steps_after("static/app.css"),
                after_other_edit: steps_after("assets/styles.scss"),
            };
            let _ = fs::remove_dir_all(&root);
            report
        }

        fn assert_report(
            Report {
                after_static_edit,
                after_other_edit,
            }: Report,
        ) -> Result<(), String> {
            if !after_static_edit.is_empty() {
                return Err(format!("a static edit ran {after_static_edit:?}"));
            }
            if after_other_edit != ["cargo", "cargo wasm", "wasm-bindgen"] {
                return Err(format!("an edit to a stylesheet ran {after_other_edit:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.server-binary+1/test]
    #[test]
    fn servers_that_cannot_run_are_named() -> Result<(), String> {
        struct Report {
            without_binary: String,
            /// The binary was never made, or is gone.
            binary: PathBuf,
            missing_binary: String,
        }

        fn produce() -> Report {
            let root = temp_dev_project();
            let runner = RecordingRunner::default();
            let start = || {
                let config = DevConfig::for_project(&root);
                let mut session = DevSession::new(config, &runner, ChildServerProcess::default())?;
                session.initial_start()
            };
            let error = |outcome: io::Result<()>| outcome.unwrap_err().to_string();
            let missing_binary = error(start());
            let target = read_metadata::<Workspace>(&mut cargo_metadata(&root)).unwrap();
            fs::remove_file(root.join("src/main.rs")).unwrap();
            let without_binary = error(start());
            let _ = fs::remove_dir_all(&root);
            Report {
                without_binary,
                binary: target
                    .target_dir
                    .join(format!("debug/live-demo{EXE_SUFFIX}")),
                missing_binary,
            }
        }

        fn assert_report(
            Report {
                without_binary,
                binary,
                missing_binary,
            }: Report,
        ) -> Result<(), String> {
            if !without_binary.contains("no binary") || !without_binary.contains("src/main.rs") {
                return Err(format!("an app without a binary gave {without_binary:?}"));
            }
            if !missing_binary.contains(&format!("cannot start `{}`", binary.display())) {
                return Err(format!("{binary:?} is not there, but {missing_binary:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.server-binary+1/test]
    #[test]
    fn renamed_servers_keep_their_sources() -> Result<(), String> {
        struct Report {
            shared: PathBuf,
            sources: BTreeSet<PathBuf>,
        }

        fn produce() -> Report {
            let root = temp_dev_project();
            let binary = "[[bin]]\nname = \"dev-server\"\npath = \"src/main.rs\"\n";
            let manifest = fs::read_to_string(root.join("Cargo.toml")).unwrap();
            fs::write(root.join("Cargo.toml"), manifest + binary).unwrap();
            let runner = RecordingRunner::default();
            let config = DevConfig::for_project(&root);
            let mut session = DevSession::new(config, &runner, FakeServer::default()).unwrap();
            // The environment may name another target directory, for real builds.
            let binary = session.server_binary.file_name().unwrap();
            session.server_binary = root.join(binary);

            let shared = root.with_extension("shared").join("words.rs");
            let dep_info = format!("dev-server: {}\n", shared.display());
            fs::write(root.join("dev-server.d"), dep_info).unwrap();
            let sources = session.outside_sources();
            let _ = fs::remove_dir_all(&root);
            Report { shared, sources }
        }

        fn assert_report(Report { shared, sources }: Report) -> Result<(), String> {
            if !sources.contains(&shared) {
                return Err(format!("edits of {shared:?} do not count: {sources:?}"));
            }
            Ok(())
        }

        assert_report(produce())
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
            fs::write(member.join("src/main.rs"), "").unwrap();
            fs::write(
                member.join("Cargo.toml"),
                "[package]\nname = \"site\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
                 [lib]\ncrate-type = [\"cdylib\", \"rlib\"]\n",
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
            let target = read_metadata::<Workspace>(&mut cargo_metadata(&member))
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
            if binary != Some(target.join(format!("debug/site{EXE_SUFFIX}"))) {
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
                pkg_dir.join("client_bg.wasm"),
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
            session.server_binary = self.root.join("target/app");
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

    // [spec:frosh:req:cli.smart-dev-watcher+12/test]
    #[test]
    fn edits_reach_every_crate_they_are_compiled_into() -> Result<(), String> {
        struct Step {
            edits: &'static [(&'static str, &'static str)],
            served_wasm: String,
            packaged: usize,
            restarts: usize,
        }

        const EDITS: [&[(&str, &str)]; 10] = [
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
            &[("Cargo.lock", "# Cargo knows whether this matters")],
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

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum When {
        BeforeTheScript,
        ByTheScript,
        AfterTheScript,
        WhilePackaging,
    }

    /// Writes a static file in the middle of a build, and waits for the browser
    /// to be told.
    struct BusyCargo {
        cargo: FakeCargo,
        package_id: String,
        /// What to write in the next build.
        write: Cell<Option<(When, &'static str)>>,
        version: PathBuf,
        reloaded: Cell<bool>,
        /// Long if the browser is to be told, for a busy machine.
        patience: Cell<Duration>,
    }

    impl BusyCargo {
        fn write_if(&self, now: When) -> io::Result<()> {
            // Files that are written one after another get different times.
            thread::sleep(Duration::from_millis(10));
            if let Some((when, file)) = self.write.get()
                && when == now
            {
                fs::write(self.cargo.root.join(file), "new")?;
                thread::sleep(Duration::from_millis(10));
            }
            Ok(())
        }

        fn watch(&self, shown: &[u8], patience: Duration) -> io::Result<()> {
            let deadline = Instant::now() + patience;
            while !self.reloaded.get() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(20));
                self.reloaded.set(fs::read(&self.version)? != shown);
            }
            Ok(())
        }
    }

    impl CommandRunner for BusyCargo {
        fn run(&self, spec: &CommandSpec) -> io::Result<()> {
            if self.write.get().is_some() {
                let shown = fs::read(&self.version)?;
                self.write_if(When::WhilePackaging)?;
                self.watch(&shown, self.patience.get())?;
            }
            self.write.set(None);
            self.cargo.run(spec)
        }

        fn run_reading(&self, spec: &CommandSpec, on_line: &mut dyn FnMut(&str)) -> io::Result<()> {
            let out_dir = self.cargo.root.join("target/out");
            let mut say_done = |package: &str| {
                let message = json!({
                    "reason": "build-script-executed", "package_id": package, "out_dir": out_dir,
                });
                on_line(&message.to_string());
            };
            // The script runs once, though Cargo compiles twice.
            if self.write.get().is_some() && !spec.args.iter().any(|arg| arg.starts_with("wasm32"))
            {
                fs::create_dir_all(&out_dir)?;
                let shown = fs::read(&self.version)?;
                self.write_if(When::BeforeTheScript)?;
                fs::write(out_dir.join("../invoked.timestamp"), "")?;
                self.write_if(When::ByTheScript)?;
                say_done("path+file:///elsewhere#other@1.0.0");
                let is_told = self.patience.get() > Duration::from_secs(1);
                self.watch(&shown, Duration::from_millis(200))?;
                if self.reloaded.get() && !is_told {
                    return Err(io::Error::other("told before the script was done"));
                }
                say_done(&self.package_id);
                self.write_if(When::AfterTheScript)?;
                if self
                    .write
                    .get()
                    .is_some_and(|(when, _)| when != When::WhilePackaging)
                {
                    self.watch(&shown, self.patience.get())?;
                }
            } else {
                say_done(&self.package_id);
            }
            self.cargo.run(spec)
        }
    }

    // [spec:frosh:req:cli.smart-dev-watcher+12/test]
    #[test]
    fn static_edits_during_a_build_show_at_once() -> Result<(), String> {
        /// One that could write anything, and one that only writes its stylesheet.
        const SCRIPTS: [&str; 2] = [
            "fn main() { std::fs::write(\"public/routes.json\", \"{}\"); }",
            "fn main() { frosh_build::build(); }",
        ];
        /// By which script the app is built, and whether the browser is told before
        /// the build ends.
        const WRITES: [(usize, When, &str, bool); 13] = [
            (0, When::BeforeTheScript, "static/app.css", true),
            (0, When::ByTheScript, "static/styles.css", false),
            (0, When::ByTheScript, "public/routes.json", false),
            (0, When::AfterTheScript, "public/logo.svg", true),
            (0, When::AfterTheScript, "static/.app.css.swp", false),
            (0, When::WhilePackaging, "static/icon.svg", true),
            (0, When::WhilePackaging, "static/icon.svg~", false),
            // These are files that people edit.
            (0, When::ByTheScript, "public/logo.svg", true),
            (0, When::ByTheScript, "static/icon.svg", true),
            // The script still writes this one alone.
            (0, When::ByTheScript, "static/styles.css", false),
            // The first edit of a file, which the script is known not to write.
            (1, When::ByTheScript, "static/first.css", true),
            (1, When::ByTheScript, "static/styles.css", false),
            (1, When::BeforeTheScript, "public/first.svg", true),
        ];

        fn produce() -> [io::Result<bool>; 13] {
            let cargo = FakeCargo::new();
            fs::create_dir_all(cargo.root.join("public")).unwrap();
            fs::create_dir_all(cargo.root.join("assets")).unwrap();
            fs::write(cargo.root.join("assets/styles.scss"), "").unwrap();
            fs::write(cargo.root.join("build.rs"), SCRIPTS[0]).unwrap();
            let workspace: Workspace = read_metadata(&mut cargo_metadata(&cargo.root)).unwrap();
            let runner = BusyCargo {
                package_id: workspace.package_in(&cargo.root).unwrap().id.clone(),
                version: cargo.root.join("dist/page-version"),
                cargo,
                write: Cell::default(),
                reloaded: Cell::default(),
                patience: Cell::default(),
            };
            let root = &runner.cargo.root;
            let config = DevConfig {
                poll_interval: Duration::from_millis(20),
                ..DevConfig::for_project(root)
            };
            let mut session = DevSession::new(config, &runner, FakeServer::default()).unwrap();
            session.initial_start().unwrap();
            let told = WRITES.map(|(script, when, file, is_told)| {
                fs::write(root.join("build.rs"), SCRIPTS[script]).unwrap();
                let patience = if is_told { 10_000 } else { 400 };
                runner.patience.set(Duration::from_millis(patience));
                runner.write.set(Some((when, file)));
                runner.reloaded.set(false);
                let edited = root.join("assets/styles.scss");
                let built = session.handle_changes(&[edited]);
                let is_told = runner.reloaded.get();
                // The watcher reports it afterwards, whoever wrote it.
                session.handle_changes(&[root.join(file)])?;
                built.map(|_| is_told)
            });
            let _ = fs::remove_dir_all(root);
            told
        }

        fn assert_report(told: [io::Result<bool>; 13]) -> Result<(), String> {
            for ((_, when, file, expected), told) in WRITES.into_iter().zip(told) {
                let told = told.map_err(|err| format!("{file} {when:?}: {err}"))?;
                if told != expected {
                    return Err(format!("{file} {when:?} told the browser: {told}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    #[test]
    fn a_failing_first_build_ends_frosh_dev() -> Result<(), String> {
        struct Report {
            missing_project: io::Result<()>,
            broken_route: io::Result<()>,
        }

        fn produce() -> Report {
            let cargo = FakeCargo::new();
            let run = |dir: &Path| run_dev_loop(DevConfig::for_project(dir), &cargo);
            fs::write(cargo.root.join("src/route.rs"), "broken").unwrap();
            let report = Report {
                missing_project: run(&cargo.root.join("none")),
                broken_route: run(&cargo.root),
            };
            let _ = fs::remove_dir_all(&cargo.root);
            report
        }

        fn assert_report(
            Report {
                missing_project,
                broken_route,
            }: Report,
        ) -> Result<(), String> {
            if missing_project.err().map(|err| err.kind()) != Some(io::ErrorKind::NotFound) {
                return Err("a missing project is not reported as such".to_owned());
            }
            match broken_route {
                Err(err) if err.to_string() == "does not compile" => Ok(()),
                outcome => Err(format!("a broken app gave {outcome:?}")),
            }
        }

        assert_report(produce())
    }

    /// On Unix the server itself sees to this, in frosh-server.
    // [spec:frosh:req:cli.dev-shutdown+1/test]
    #[cfg(windows)]
    #[test]
    fn servers_end_with_a_killed_frosh_dev() -> Result<(), String> {
        use std::collections::BTreeMap;
        use std::io::{BufRead, BufReader};
        use std::process::{Command, Stdio};
        use std::sync::mpsc;

        use super::ChildServerProcess;

        const TEST: &str = "dev::tests::servers_end_with_a_killed_frosh_dev";
        const ROLE: &str = "FROSH_TEST_ROLE";

        struct Report {
            started: Option<String>,
            ended: Option<String>,
        }

        fn produce() -> Report {
            let this_test = std::env::current_exe().unwrap();
            let args = ["--exact", TEST, "--nocapture"];
            match std::env::var(ROLE).as_deref() {
                Ok("server") => {
                    println!("the server is up");
                    thread::sleep(Duration::from_secs(60));
                }
                Ok("frosh dev") => {
                    let server = CommandSpec {
                        program: this_test.to_string_lossy().into_owned(),
                        args: args.map(ToOwned::to_owned).to_vec(),
                        cwd: std::env::temp_dir(),
                        env: BTreeMap::from([(ROLE.to_owned(), "server".to_owned())]),
                    };
                    let mut process = ChildServerProcess::default();
                    process.start(&server).unwrap();
                    thread::sleep(Duration::from_secs(60));
                }
                _ => {}
            }
            let mut frosh_dev = Command::new(this_test)
                .args(args)
                .env(ROLE, "frosh dev")
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            // The server has it too, so it ends when both processes have.
            let mut output = BufReader::new(frosh_dev.stdout.take().unwrap()).lines();
            let (tx, rx) = mpsc::channel();
            thread::spawn(move || {
                let started = output.find(|line| line.as_ref().unwrap().contains("is up"));
                tx.send(started.unwrap().unwrap()).unwrap();
                output.for_each(drop);
                tx.send("ended".to_owned()).unwrap();
            });
            let next = || rx.recv_timeout(Duration::from_secs(20)).ok();
            let started = next();
            frosh_dev.kill().unwrap();
            frosh_dev.wait().unwrap();
            Report {
                started,
                ended: next(),
            }
        }

        fn assert_report(Report { started, ended }: Report) -> Result<(), String> {
            started.ok_or("the server never started")?;
            ended.ok_or("the server outlived frosh dev")?;
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.stale-assets-warning+3/test]
    #[test]
    fn restarted_apps_find_their_assets_current() -> Result<(), String> {
        struct Report {
            packaged: usize,
            starts: usize,
            sources: ClientSources,
        }

        fn produce() -> Report {
            let cargo = FakeCargo::new();
            let mut session = cargo.start();
            // Cargo has nothing to compile for a file that no module names.
            let island = cargo.root.join("src/islands/unused.rs");
            fs::write(&island, "").unwrap();
            session.handle_changes(&[island]).unwrap();
            let route = cargo.root.join("src/route.rs");
            fs::write(&route, "route changed").unwrap();
            session.handle_changes(&[route]).unwrap();
            let manifest = fs::read(cargo.root.join("dist/frosh-assets.json")).unwrap();
            let manifest: BuildManifest = serde_json::from_slice(&manifest).unwrap();
            let _ = fs::remove_dir_all(&cargo.root);
            Report {
                packaged: cargo.packaged.get(),
                starts: session.server.starts,
                sources: manifest.sources,
            }
        }

        fn assert_report(
            Report {
                packaged,
                starts,
                sources,
            }: Report,
        ) -> Result<(), String> {
            if (packaged, starts) != (1, 2) {
                return Err(format!("packaged {packaged} times, started {starts} times"));
            }
            if !sources.contains_key("../src/islands/unused.rs") {
                return Err(format!("the app would warn of a new file: {sources:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.smart-dev-watcher+12/test]
    #[test]
    fn sessions_know_their_sources_elsewhere() -> Result<(), String> {
        struct Report {
            sources: Vec<String>,
        }

        fn produce() -> Report {
            let cargo = FakeCargo::new();
            let root = fs::canonicalize(&cargo.root).unwrap();
            for (file, text) in [
                ("shared lib/Cargo.toml", ""),
                ("shared lib/src/lib.rs", ""),
                ("shared lib/macros/Cargo.toml", ""),
                ("shared lib/macros/src/lib.rs", ""),
                ("ui/word.js", ""),
                ("ui/mapped.js", ""),
                ("target/out/written.rs", ""),
                ("ui/package.json", ""),
                ("ui/jsconfig.json", ""),
                ("ui/tsconfig.json", "{ \"extends\": \"../base.json\" }"),
                ("base.json", ""),
                ("deno.jsonc", "// Nothing in it yet."),
                ("app/js_islands/Hello.js", "import '../../ui/word.js'"),
            ] {
                let file = root.join(file);
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                fs::write(file, text).unwrap();
            }
            let mut session = cargo.start();
            session.build.project_dir = root.join("app");
            // As the bundler listed it.
            session.scripts = [root.join("ui/mapped.js")].into();
            session.plan.workspace.root = root.clone();
            let libs = [
                "shared lib/src/lib.rs",
                "shared lib/macros/src/lib.rs",
                "target/out/written.rs",
            ];
            let libs = libs.map(|lib| root.join(lib).display().to_string().replace(' ', "\\ "));
            let dep_info = format!("/target/app: {}\n", libs.join(" "));
            fs::write(root.join("target/app.d"), dep_info).unwrap();
            let sources = session.outside_sources();
            // The machine may have a config above its folder for temporary files.
            let is_there = |file: &&PathBuf| file.is_file() || file.ends_with("Cargo.lock");
            let sources = sources
                .iter()
                .filter(is_there)
                .filter_map(|file| file.strip_prefix(&root).ok());
            let sources = sources.map(|file| file.display().to_string()).collect();
            let _ = fs::remove_dir_all(&cargo.root);
            Report { sources }
        }

        fn assert_report(Report { sources }: Report) -> Result<(), String> {
            let expected = [
                "Cargo.lock",
                "Cargo.toml",
                "app/js_islands/Hello.js",
                "base.json",
                "deno.jsonc",
                "shared lib/Cargo.toml",
                "shared lib/macros/Cargo.toml",
                "shared lib/macros/src/lib.rs",
                "shared lib/src/lib.rs",
                "target/out/written.rs",
                "ui/jsconfig.json",
                "ui/mapped.js",
                "ui/package.json",
                "ui/tsconfig.json",
                "ui/word.js",
            ];
            if sources != expected {
                return Err(format!("the sources are {sources:?}"));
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
            scripts: BTreeSet<PathBuf>,
        }

        fn produce() -> Report {
            let cargo = FakeCargo::new();
            let config = BuildConfig {
                out_dir: cargo.root.join("built"),
                ..BuildConfig::for_project(&cargo.root)
            };
            let built = run_build(&config, &cargo).unwrap().manifest;
            let scripts = cargo.start().scripts;
            let developed = fs::read(cargo.root.join("dist/frosh-assets.json")).unwrap();
            let _ = fs::remove_dir_all(&cargo.root);
            Report {
                built,
                developed: serde_json::from_slice(&developed).unwrap(),
                scripts,
            }
        }

        fn assert_report(
            Report {
                built,
                developed,
                scripts,
            }: Report,
        ) -> Result<(), String> {
            if !scripts.is_empty() {
                return Err(format!("an app without scripts watches {scripts:?}"));
            }
            if !built.entries.contains_key("/_frosh/client_bg.wasm") || built != developed {
                return Err(format!("built {built:?}, but developed {developed:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.smart-dev-watcher+12/test]
    #[test]
    fn invalid_routes_are_reported_until_they_are_fixed() -> Result<(), String> {
        struct Report {
            errors: [String; 2],
            after_fix: Result<DevReaction, String>,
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
            fs::rename(&invalid, routes.join("[post_id].rs")).unwrap();
            let after_fix = edit(&invalid);
            let _ = fs::remove_dir_all(&cargo.root);
            Report { errors, after_fix }
        }

        fn assert_report(Report { errors, after_fix }: Report) -> Result<(), String> {
            for error in errors {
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
